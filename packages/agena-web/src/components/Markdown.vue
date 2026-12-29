<script setup lang="ts">
import { appConversationLink } from '@/app/navigation/appConversationLink'
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { onClickOutside } from '@vueuse/core'
import { RiListUnordered } from '@remixicon/vue'
import { useI18n } from 'vue-i18n'
import { renderMermaid } from '@/lib/mermaidRenderer'
import {
  markdownCodePreview,
  renderMarkdown,
  renderMarkdownPlainText,
  type MarkdownUiLabels,
  type MarkdownReferences,
} from '@/lib/markdown'
import { highlightCodeToHtml } from '@/lib/highlight'
import { useNearViewport } from '@/composables/useNearViewport'
import { createMarkdownStreamKey, releaseMarkdownStream, renderMarkdownAsync } from '@/lib/markdownAsync'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import { copyTextToClipboard } from '@/lib/clipboard'
import { useWorkspaceNavigation } from '@/app/navigation/useWorkspaceNavigation'
import { extractFileUriPath, resolveWorkspaceFileLink, resolveWorkspaceMediaUrl } from '@/lib/workspaceLinks'
import { loadBrowserResource, openResource, downloadResource } from '@/lib/authenticatedResources'
import { browserResourceUrl, isAuthenticatedResourceUrl } from '@/lib/resourceUrls'
import { attachmentPreviewUrl } from '@/lib/attachmentLinks'
import { useDirectoryStore } from '@/stores/directory'
import { useChatStore } from '@/stores/chat'
import { queryText, resourceDirectory } from '@/app/workspace/resourceDirectory'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore, type ImageViewerItem } from '@/stores/ui'
import { isPlainNavigationKey, navigationIndex } from '@/lib/keyboardNavigation'

const props = withDefaults(
  defineProps<{
    content: string
    references?: MarkdownReferences
    mode?: 'markdown' | 'plain'
    sourcePath?: string
    sessionId?: string
    revealAnchor?: string
    revealRequestSeq?: number
    // When true, debounce markdown parsing to avoid re-rendering on every SSE chunk.
    stream?: boolean
    streamDebounceMs?: number
  }>(),
  {
    mode: 'markdown',
    sourcePath: '',
    sessionId: '',
    revealAnchor: '',
    revealRequestSeq: 0,
    stream: false,
    streamDebounceMs: 60,
  },
)

const SYNC_MARKDOWN_CHAR_LIMIT = 8192
const MARKDOWN_HTML_CACHE_MAX_ENTRIES = 512
const MARKDOWN_HTML_CACHE_MAX_CHARS = 4 * 1024 * 1024

type MarkdownHtmlCacheEntry = {
  parts: string[]
  chars: number
}

type MarkdownHtmlCacheState = {
  entries: Map<string, MarkdownHtmlCacheEntry>
  totalChars: number
}

function markdownHtmlCacheState(): MarkdownHtmlCacheState {
  const g = globalThis as typeof globalThis & { __agenaMarkdownHtmlCacheState?: MarkdownHtmlCacheState }
  if (!g.__agenaMarkdownHtmlCacheState) {
    g.__agenaMarkdownHtmlCacheState = {
      entries: new Map<string, MarkdownHtmlCacheEntry>(),
      totalChars: 0,
    }
  }
  return g.__agenaMarkdownHtmlCacheState
}

function getCachedMarkdownHtml(key: string): string[] | undefined {
  const state = markdownHtmlCacheState()
  const found = state.entries.get(key)
  if (!found) return undefined
  state.entries.delete(key)
  state.entries.set(key, found)
  return found.parts
}

function setCachedMarkdownHtml(key: string, parts: string[]) {
  const state = markdownHtmlCacheState()
  const existing = state.entries.get(key)
  if (existing) {
    state.totalChars -= existing.chars
    state.entries.delete(key)
  }
  const chars = parts.reduce((sum, part) => sum + part.length, 0) + key.length
  if (chars > MARKDOWN_HTML_CACHE_MAX_CHARS) return
  state.entries.set(key, { parts, chars })
  state.totalChars += chars
  while (state.entries.size > MARKDOWN_HTML_CACHE_MAX_ENTRIES || state.totalChars > MARKDOWN_HTML_CACHE_MAX_CHARS) {
    const oldest = state.entries.entries().next().value
    if (!oldest) break
    state.totalChars -= oldest[1].chars
    state.entries.delete(oldest[0])
  }
}

type MermaidCacheEntry = {
  svg: string
  width?: number
  height?: number
  bindFunctions?: (element: Element) => void
}

const MERMAID_CACHE_MAX_ENTRIES = 128

function mermaidCacheMap(): Map<string, MermaidCacheEntry> {
  const g = globalThis as typeof globalThis & { __agenaMermaidCacheMap?: Map<string, MermaidCacheEntry> }
  if (!g.__agenaMermaidCacheMap) {
    g.__agenaMermaidCacheMap = new Map<string, MermaidCacheEntry>()
  }
  return g.__agenaMermaidCacheMap
}

function getCachedMermaid(key: string): MermaidCacheEntry | undefined {
  const cache = mermaidCacheMap()
  const found = cache.get(key)
  if (!found) return undefined
  cache.delete(key)
  cache.set(key, found)
  return found
}

function setCachedMermaid(key: string, entry: MermaidCacheEntry) {
  const cache = mermaidCacheMap()
  if (cache.has(key)) cache.delete(key)
  cache.set(key, entry)
  while (cache.size > MERMAID_CACHE_MAX_ENTRIES) {
    const oldestKey = cache.keys().next().value
    if (oldestKey === undefined) break
    cache.delete(oldestKey)
  }
}

const html = ref<string[]>([])
const markdownStreamKey = createMarkdownStreamKey()
let renderedContent: string | undefined
let renderedLabels = ''
const pane = useWorkspacePaneContext()
let parseController: AbortController | undefined
let renderVersion = 0
const rootEl = ref<HTMLElement | null>(null)
const nearViewport = useNearViewport(rootEl)
const deferredHtml = computed(() => renderMarkdownPlainText(props.content))
let timer: number | null = null
let copiedTimer: number | null = null
let mermaidTimer: number | null = null
let lastRevealAnchorKey = ''
let imageObserver: IntersectionObserver | null = null
const mediaResources = new Map<
  HTMLElement,
  { source: string; controller: AbortController; release: () => void; url?: string }
>()

function releaseMarkdownMedia(all = false) {
  for (const [node, resource] of mediaResources) {
    if (!all && rootEl.value?.contains(node)) continue
    resource.controller.abort()
    resource.release()
    mediaResources.delete(node)
  }
}

function loadMarkdownMediaSource(node: HTMLElement, source: string, ready: (url: string) => void, failed: () => void) {
  const previous = mediaResources.get(node)
  if (previous?.source === source) {
    if (previous.url) ready(previous.url)
    return
  }
  previous?.controller.abort()
  previous?.release()
  mediaResources.delete(node)
  if (!isAuthenticatedResourceUrl(source)) {
    const safeUrl = browserResourceUrl(source)
    if (safeUrl) ready(safeUrl)
    else failed()
    return
  }
  const resource = { source, controller: new AbortController(), release: () => {}, url: '' }
  mediaResources.set(node, resource)
  void loadBrowserResource(source, resource.controller.signal)
    .then((loaded) => {
      if (
        resource.controller.signal.aborted ||
        mediaResources.get(node) !== resource ||
        !rootEl.value?.contains(node)
      ) {
        loaded.release()
        return
      }
      resource.release = loaded.release
      resource.url = loaded.url
      ready(loaded.url)
    })
    .catch(() => {
      if (!resource.controller.signal.aborted && mediaResources.get(node) === resource) {
        mediaResources.delete(node)
        failed()
      }
    })
}

type MarkdownImageSizeMeta = {
  width: number
  height: number
  touchedAt: number
}

type MarkdownImageCacheState = {
  sizeBySrc: Map<string, MarkdownImageSizeMeta>
  loadedSrc: Set<string>
  storageLoaded: boolean
  persistTimer: number | null
}

const MD_IMAGE_PLACEHOLDER_SRC = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=='
const MD_IMAGE_SIZE_CACHE_STORAGE_KEY = 'agena.markdown.image-size-cache'
const MD_IMAGE_SIZE_CACHE_LIMIT = 320

function markdownImageCacheState(): MarkdownImageCacheState {
  const g = globalThis as typeof globalThis & { __agenaMarkdownImageCacheState?: MarkdownImageCacheState }
  if (!g.__agenaMarkdownImageCacheState) {
    g.__agenaMarkdownImageCacheState = {
      sizeBySrc: new Map<string, MarkdownImageSizeMeta>(),
      loadedSrc: new Set<string>(),
      storageLoaded: false,
      persistTimer: null,
    }
  }
  return g.__agenaMarkdownImageCacheState
}

function loadMarkdownImageSizeCacheFromStorage() {
  const state = markdownImageCacheState()
  if (state.storageLoaded) return
  state.storageLoaded = true

  if (typeof window === 'undefined') return
  let raw = ''
  try {
    raw = String(window.localStorage.getItem(MD_IMAGE_SIZE_CACHE_STORAGE_KEY) || '')
  } catch {
    return
  }
  if (!raw) return

  try {
    const parsed = JSON.parse(raw)
    if (!Array.isArray(parsed)) return
    for (const entry of parsed) {
      if (!entry || typeof entry !== 'object') continue
      const src = typeof (entry as { src?: unknown }).src === 'string' ? String((entry as { src?: unknown }).src) : ''
      const width = Number((entry as { width?: unknown }).width)
      const height = Number((entry as { height?: unknown }).height)
      const touchedAt = Number((entry as { touchedAt?: unknown }).touchedAt)
      if (!src || !Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) continue
      state.sizeBySrc.set(src, {
        width: Math.max(1, Math.round(width)),
        height: Math.max(1, Math.round(height)),
        touchedAt: Number.isFinite(touchedAt) ? touchedAt : Date.now(),
      })
    }
  } catch {
    // Ignore malformed cache payload.
  }
}

function schedulePersistMarkdownImageSizeCache() {
  if (typeof window === 'undefined') return
  const state = markdownImageCacheState()
  if (state.persistTimer !== null) return

  state.persistTimer = window.setTimeout(() => {
    state.persistTimer = null
    const entries = Array.from(state.sizeBySrc.entries())
      .sort((a, b) => (b[1].touchedAt || 0) - (a[1].touchedAt || 0))
      .slice(0, MD_IMAGE_SIZE_CACHE_LIMIT)
      .map(([src, meta]) => ({
        src,
        width: meta.width,
        height: meta.height,
        touchedAt: meta.touchedAt,
      }))

    try {
      window.localStorage.setItem(MD_IMAGE_SIZE_CACHE_STORAGE_KEY, JSON.stringify(entries))
    } catch {
      // Ignore storage quota / privacy mode failures.
    }
  }, 260)
}

function cachedMarkdownImageSize(src: string): MarkdownImageSizeMeta | null {
  const key = String(src || '').trim()
  if (!key) return null
  loadMarkdownImageSizeCacheFromStorage()
  const state = markdownImageCacheState()
  const found = state.sizeBySrc.get(key)
  if (!found) return null
  found.touchedAt = Date.now()
  return found
}

function rememberMarkdownImageSize(src: string, width: number, height: number) {
  const key = String(src || '').trim()
  if (!key) return
  const w = Math.max(1, Math.round(Number(width) || 0))
  const h = Math.max(1, Math.round(Number(height) || 0))
  if (!w || !h) return

  const state = markdownImageCacheState()
  state.sizeBySrc.set(key, { width: w, height: h, touchedAt: Date.now() })
  state.loadedSrc.add(key)

  if (state.sizeBySrc.size > MD_IMAGE_SIZE_CACHE_LIMIT * 1.35) {
    const sorted = Array.from(state.sizeBySrc.entries()).sort((a, b) => (b[1].touchedAt || 0) - (a[1].touchedAt || 0))
    state.sizeBySrc = new Map(sorted.slice(0, MD_IMAGE_SIZE_CACHE_LIMIT))
  }

  schedulePersistMarkdownImageSizeCache()
}

function markMarkdownImageLoaded(src: string) {
  const key = String(src || '').trim()
  if (!key) return
  markdownImageCacheState().loadedSrc.add(key)
}

function hasMarkdownImageLoaded(src: string): boolean {
  const key = String(src || '').trim()
  if (!key) return false
  return markdownImageCacheState().loadedSrc.has(key)
}

// Table of Contents
type TocItem = { id: string; text: string; level: number }
const toc = ref<TocItem[]>([])
const showToc = ref(false)
const tocMenuRef = ref<HTMLElement | null>(null)
const tocTriggerRef = ref<HTMLButtonElement | null>(null)
const tocId = `${useId()}-markdown-toc`

function onTocKeydown(event: KeyboardEvent) {
  if (!isPlainNavigationKey(event) || event.shiftKey) return
  if (event.key === 'Escape' && showToc.value) {
    event.preventDefault()
    event.stopPropagation()
    showToc.value = false
    tocTriggerRef.value?.focus({ preventScroll: true })
    return
  }
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return
  event.preventDefault()
  event.stopPropagation()
  showToc.value = true
  nextTick(() => {
    const items = Array.from(tocMenuRef.value?.querySelectorAll<HTMLButtonElement>('[data-markdown-toc-item]') || [])
    const index = navigationIndex(event.key, items.indexOf(event.target as HTMLButtonElement), items.length)
    if (index !== null) {
      items[index]?.focus({ preventScroll: true })
      items[index]?.scrollIntoView({ block: 'nearest', inline: 'nearest' })
    }
  })
}

function onTocFocusout(event: FocusEvent) {
  if (!(event.relatedTarget instanceof Node) || !tocMenuRef.value?.contains(event.relatedTarget)) showToc.value = false
}

onClickOutside(tocMenuRef, () => {
  showToc.value = false
})

function scanToc() {
  if (!rootEl.value) {
    toc.value = []
    return
  }
  const headings = rootEl.value.querySelectorAll('h1, h2, h3, h4, h5, h6')
  const items: TocItem[] = []

  headings.forEach((h) => {
    // Only include headings that have our generated ID (meaning they have valid content)
    const id = h.getAttribute('data-oc-id')
    if (id) {
      items.push({
        id,
        text: h.textContent || '',
        level: parseInt(h.tagName.substring(1), 10),
      })
    }
  })

  toc.value = items
}

function decodeAnchorId(rawId: string): string {
  const input = String(rawId || '').trim()
  if (!input) return ''
  try {
    return decodeURIComponent(input)
  } catch {
    return input
  }
}

function findHeadingByAnchor(rawId: string): HTMLElement | null {
  const id = decodeAnchorId(rawId)
  if (!id) return null

  const escaped = id.replace(/"/g, '\\"')
  let heading = rootEl.value?.querySelector(`[data-oc-id="${escaped}"]`) as HTMLElement | null
  if (heading) return heading

  // Loose match: normalize punctuation differences between external sluggers and ours.
  const normalize = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, '')
  const target = normalize(id)
  if (!target) return null

  const headings = rootEl.value?.querySelectorAll('[data-oc-id]')
  if (!headings) return null
  for (const h of headings) {
    const hid = h.getAttribute('data-oc-id') || ''
    if (normalize(hid) === target) {
      heading = h as HTMLElement
      break
    }
  }

  return heading
}

function scrollToAnchor(rawId: string): boolean {
  const heading = findHeadingByAnchor(rawId)
  if (!heading) return false
  heading.scrollIntoView({ behavior: 'smooth', block: 'start' })
  return true
}

function scrollToHeading(id: string) {
  showToc.value = false
  tocTriggerRef.value?.focus({ preventScroll: true })
  scrollToAnchor(id)
}

const toasts = useToastsStore()
const directoryStore = useDirectoryStore()
const chat = useChatStore()
const mediaSessionId = computed(() => props.sessionId || queryText(pane?.route.value.query.sessionId))
const linkWorkspaceRoot = computed(() => {
  const query = pane?.route.value.query || {}
  return (
    chat.getSessionDirectory(mediaSessionId.value) ||
    resourceDirectory(query, directoryStore.currentDirectory || '')
  )
})
const ui = useUiStore()
const workspaceNavigation = useWorkspaceNavigation()
const { t } = useI18n()

function buildMarkdownLabels(): Partial<MarkdownUiLabels> {
  return {
    copyTitle: t('codeBlock.copy'),
    copyCodeAria: t('codeBlock.copyAria'),
    copyDiagramSourceAria: t('codeBlock.copyDiagramSourceAria'),
    toggleCodeAria: t('codeBlock.toggleCodeAria'),
    toggleDiagramAria: t('codeBlock.toggleDiagramAria'),
    expandTitle: t('codeBlock.expand'),
    expandCodeAria: t('codeBlock.expandAria'),
    expandDiagramAria: t('codeBlock.expandDiagramAria'),
    expandLinesTitle: (lines: number) => t('codeBlock.expandLines', { lines }),
  }
}

function clearTimer() {
  if (timer !== null) {
    window.clearTimeout(timer)
    timer = null
  }
}

function buildMarkdownOptionsKey(labels: Partial<MarkdownUiLabels>): string {
  return JSON.stringify({
    ...labels,
    expandLinesTitle: labels.expandLinesTitle?.(1),
    references: props.references,
  })
}

function markdownRenderCacheKey(content: string, optionsKey: string): string {
  return `${optionsKey}\0${content}`
}

function commitRenderedMarkdown(content: string, labelKey: string, rendered: string[], hydrateAsync: boolean) {
  renderedContent = content
  renderedLabels = labelKey
  resetMermaid()
  if (imageObserver) {
    imageObserver.disconnect()
    imageObserver = null
  }
  html.value = rendered
  // Scan TOC and rewrite local media links after rendering.
  nextTick(() => {
    scanToc()
    hydrateWorkspaceMedia()
    if (hydrateAsync) scheduleHydrateMermaid()
    else hydrateMermaid(true)
  })
}

async function updateNow(allowAsyncWorker = true) {
  const labels = buildMarkdownLabels()
  const labelKey = buildMarkdownOptionsKey(labels)
  const content = props.content
  const cacheKey = markdownRenderCacheKey(content, labelKey)
  const hydrateAsync = nearViewport.value && (!pane || pane.isVisible.value)

  if (renderedContent === content && renderedLabels === labelKey && html.value.length) {
    if (hydrateAsync) scheduleHydrateMermaid()
    else hydrateMermaid(true)
    return
  }

  const cached = getCachedMarkdownHtml(cacheKey)
  if (cached) {
    parseController?.abort()
    parseController = undefined
    ++renderVersion
    commitRenderedMarkdown(content, labelKey, cached, hydrateAsync)
    return
  }

  if (import.meta.env.SSR || content.length <= SYNC_MARKDOWN_CHAR_LIMIT) {
    parseController?.abort()
    parseController = undefined
    ++renderVersion
    let rendered: string[]
    try {
      rendered = [renderMarkdown(content, labels, props.references)]
      setCachedMarkdownHtml(cacheKey, rendered)
    } catch (error) {
      console.error('Markdown rendering failed', error)
      rendered = [renderMarkdownPlainText(content)]
    }
    commitRenderedMarkdown(content, labelKey, rendered, hydrateAsync)
    return
  }

  if (!allowAsyncWorker || !nearViewport.value || (pane && !pane.isVisible.value)) return
  parseController?.abort()
  const request = new AbortController()
  parseController = request
  const version = ++renderVersion
  let rendered: string[]
  try {
    rendered = await renderMarkdownAsync(content, labels, request.signal, markdownStreamKey, props.references)
    if (!request.signal.aborted) {
      setCachedMarkdownHtml(cacheKey, rendered)
    }
  } catch (error) {
    if (request.signal.aborted) return
    console.error('Markdown rendering failed', error)
    rendered = [renderMarkdownPlainText(props.content)]
  }
  if (version !== renderVersion || request.signal.aborted) return
  commitRenderedMarkdown(content, labelKey, rendered, true)
}

function setMarkdownImageStateClass(image: HTMLImageElement, state: 'pending' | 'loading' | 'loaded' | 'error') {
  image.dataset.ocMdImageState = state
  image.classList.remove('oc-md-image--pending', 'oc-md-image--loading', 'oc-md-image--loaded', 'oc-md-image--error')
  image.classList.add(`oc-md-image--${state}`)
}

function applyCachedMarkdownImageDimensions(image: HTMLImageElement, src: string): boolean {
  const cached = cachedMarkdownImageSize(src)
  if (!cached) return false

  image.setAttribute('width', String(cached.width))
  image.setAttribute('height', String(cached.height))
  image.style.removeProperty('width')
  image.style.removeProperty('min-height')
  image.style.setProperty('aspect-ratio', `${cached.width} / ${cached.height}`)
  return true
}

function applyFallbackMarkdownImagePlaceholder(image: HTMLImageElement) {
  const width = Number(image.getAttribute('width') || '')
  const height = Number(image.getAttribute('height') || '')
  const hasExplicitSize = Number.isFinite(width) && width > 0 && Number.isFinite(height) && height > 0
  if (hasExplicitSize) {
    image.style.setProperty('aspect-ratio', `${width} / ${height}`)
    return
  }

  image.style.setProperty('width', '100%')
  image.style.setProperty('min-height', '140px')
  image.style.setProperty('aspect-ratio', '16 / 10')
}

function applyCachedMarkdownImageDimensionsInRoot(src: string) {
  const root = rootEl.value
  if (!root) return
  for (const image of root.querySelectorAll<HTMLImageElement>('img[data-oc-md-src]')) {
    if (String(image.getAttribute('data-oc-md-src') || '').trim() !== src) continue
    applyCachedMarkdownImageDimensions(image, src)
  }
}

function recordMarkdownImageLoaded(image: HTMLImageElement, src: string) {
  const width = Number(image.naturalWidth)
  const height = Number(image.naturalHeight)
  if (Number.isFinite(width) && width > 0 && Number.isFinite(height) && height > 0) {
    rememberMarkdownImageSize(src, width, height)
    applyCachedMarkdownImageDimensionsInRoot(src)
  } else {
    markMarkdownImageLoaded(src)
  }
}

function loadMarkdownImageElement(image: HTMLImageElement) {
  const src = String(image.getAttribute('data-oc-md-src') || '').trim()
  if (!src) return

  const state = String(image.dataset.ocMdImageState || '')
  if (state === 'loaded' || state === 'loading') return

  setMarkdownImageStateClass(image, 'loading')

  let done = false
  const cleanup = () => {
    image.removeEventListener('load', handleLoad)
    image.removeEventListener('error', handleError)
  }

  const handleLoad = () => {
    if (done) return
    done = true
    cleanup()
    recordMarkdownImageLoaded(image, src)
    setMarkdownImageStateClass(image, 'loaded')
  }

  const handleError = () => {
    if (done) return
    done = true
    cleanup()
    setMarkdownImageStateClass(image, 'error')
  }

  image.addEventListener('load', handleLoad)
  image.addEventListener('error', handleError)
  loadMarkdownMediaSource(
    image,
    src,
    (url) => {
      image.setAttribute('src', url)
      if (image.complete && image.naturalWidth > 0) handleLoad()
    },
    handleError,
  )
}

function ensureMarkdownImageObserver(): IntersectionObserver | null {
  if (imageObserver) return imageObserver
  if (typeof window === 'undefined' || typeof window.IntersectionObserver === 'undefined') return null

  imageObserver = new window.IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        if (!entry.isIntersecting && entry.intersectionRatio <= 0) continue
        const image = entry.target as HTMLImageElement
        imageObserver?.unobserve(image)
        loadMarkdownImageElement(image)
      }
    },
    {
      root: null,
      rootMargin: '360px 0px',
      threshold: 0.01,
    },
  )

  return imageObserver
}

function markdownImageSourceFromNode(image: HTMLImageElement): string {
  const dataSrc = String(image.getAttribute('data-oc-md-src') || '').trim()
  if (dataSrc) return dataSrc

  const rawStored = String(image.getAttribute('data-oc-md-raw-src') || '').trim()
  if (rawStored) return resolveImageSrcForViewer(rawStored)

  const current = String(image.getAttribute('src') || image.currentSrc || image.src || '').trim()
  return resolveImageSrcForViewer(current)
}

function hydrateMarkdownImage(image: HTMLImageElement) {
  const currentRaw = String(image.getAttribute('data-oc-md-raw-src') || image.getAttribute('src') || '').trim()
  if (currentRaw && !image.getAttribute('data-oc-md-raw-src')) {
    image.setAttribute('data-oc-md-raw-src', currentRaw)
  }

  const src = resolveImageSrcForViewer(currentRaw || markdownImageSourceFromNode(image))
  if (!src) return

  if (image.getAttribute('data-oc-md-src') !== src) setMarkdownImageStateClass(image, 'pending')
  image.setAttribute('data-oc-md-src', src)
  image.setAttribute('decoding', 'async')
  image.setAttribute('draggable', 'false')
  image.setAttribute('loading', 'lazy')

  const hadCachedSize = applyCachedMarkdownImageDimensions(image, src)
  if (!hadCachedSize) {
    applyFallbackMarkdownImagePlaceholder(image)
  }

  if (hasMarkdownImageLoaded(src) && !isAuthenticatedResourceUrl(src)) {
    if (String(image.getAttribute('src') || '').trim() !== src) {
      image.setAttribute('src', src)
    }
    setMarkdownImageStateClass(image, 'loaded')
    return
  }

  if (hadCachedSize && hasMarkdownImageLoaded(src)) {
    loadMarkdownImageElement(image)
    return
  }

  const state = String(image.dataset.ocMdImageState || '')
  if (state !== 'loading' && state !== 'loaded') {
    if (String(image.getAttribute('src') || '').trim() !== MD_IMAGE_PLACEHOLDER_SRC) {
      image.setAttribute('src', MD_IMAGE_PLACEHOLDER_SRC)
    }
    setMarkdownImageStateClass(image, 'pending')
  }

  const observer = ensureMarkdownImageObserver()
  if (!observer) {
    loadMarkdownImageElement(image)
    return
  }
  observer.observe(image)
}

function hydrateWorkspaceMedia() {
  const root = rootEl.value
  if (!root) return
  releaseMarkdownMedia()

  const markdownImages = root.querySelectorAll<HTMLImageElement>('img')
  for (const image of markdownImages) {
    hydrateMarkdownImage(image)
  }

  const mediaNodes = root.querySelectorAll<HTMLElement>(
    'video[src], audio[src], video source[src], audio source[src], video source[data-oc-md-raw-src], audio source[data-oc-md-raw-src]',
  )
  for (const node of mediaNodes) {
    const src = String(node.getAttribute('data-oc-md-raw-src') || node.getAttribute('src') || '').trim()
    if (!src) continue
    node.setAttribute('data-oc-md-raw-src', src)
    const next = resolveImageSrcForViewer(src)
    if (!next) continue
    loadMarkdownMediaSource(
      node,
      next,
      (url) => {
        if (node.getAttribute('src') === url) return
        node.setAttribute('src', url)
        node.closest<HTMLMediaElement>('video, audio')?.load()
      },
      () => {
        node.removeAttribute('src')
      },
    )
  }
  // Native links cannot attach bearer headers. Keep them keyboard accessible,
  // and resolve protected destinations only when the reader opens them.
  for (const link of root.querySelectorAll<HTMLAnchorElement>('a[href], a[data-oc-resource-href]')) {
    const href = link.getAttribute('data-oc-resource-original') || link.getAttribute('href') || ''
    const destination = protectedMarkdownLink(href)
    if (!destination) {
      if (link.hasAttribute('data-oc-resource-original')) {
        link.setAttribute('href', href)
        link.removeAttribute('data-oc-resource-original')
        link.removeAttribute('data-oc-resource-href')
        link.removeAttribute('role')
        link.removeAttribute('tabindex')
      }
      continue
    }
    link.setAttribute('data-oc-resource-original', href)
    link.setAttribute('data-oc-resource-href', destination)
    link.removeAttribute('href')
    link.setAttribute('role', 'button')
    link.setAttribute('tabindex', '0')
  }
}

function resolveImageSrcForViewer(rawSrc: string): string {
  const src = String(rawSrc || '').trim()
  if (!src) return ''
  if (/^(?:https?:|data:|blob:)/i.test(src) || isAuthenticatedResourceUrl(src)) return src

  const sessionId = mediaSessionId.value
  if (sessionId && src.startsWith('agena:media:')) return attachmentPreviewUrl({ url: src, sessionId })

  const workspaceRoot = linkWorkspaceRoot.value
  if (sessionId) {
    const resolved = workspaceRoot
      ? resolveWorkspaceFileLink(src, { workspaceRoot, baseFilePath: props.sourcePath })
      : null
    const path = resolved?.path || extractFileUriPath(src) || src
    return attachmentPreviewUrl({ path, sessionId, workspaceRoot })
  }
  if (!workspaceRoot) return src

  const mediaUrl = resolveWorkspaceMediaUrl(src, {
    workspaceRoot,
    baseFilePath: props.sourcePath,
  })
  return mediaUrl || src
}

function protectedMarkdownLink(href: string): string {
  if (appConversationLink(href, window.location.origin)) return ''
  if (isAuthenticatedResourceUrl(href)) return href
  if (!mediaSessionId.value) return ''
  if (href.startsWith('agena:media:')) return attachmentPreviewUrl({ url: href, sessionId: mediaSessionId.value })
  // Links inside the workspace retain the file dock, including line/column
  // navigation. Managed session files outside it need the session media route.
  const filePath = extractFileUriPath(href)
  if (!filePath && (!href.startsWith('/') || href.startsWith('//'))) return ''
  if (resolveWorkspaceFileLink(href, { workspaceRoot: linkWorkspaceRoot.value, baseFilePath: props.sourcePath }))
    return ''
  return attachmentPreviewUrl({
    path: filePath || href,
    sessionId: mediaSessionId.value,
  })
}

function openMarkdownImagePreview(targetImage: HTMLImageElement): boolean {
  const root = rootEl.value
  if (!root) return false

  const images = Array.from(root.querySelectorAll<HTMLImageElement>('img'))
  if (!images.length) return false

  const items: ImageViewerItem[] = []
  let activeIndex = -1

  for (const image of images) {
    const src = markdownImageSourceFromNode(image)
    if (!src) continue

    const alt = String(image.getAttribute('alt') || '').trim()
    const title = String(image.getAttribute('title') || alt).trim()
    const key = String(image.getAttribute('data-oc-md-image-key') || src).trim()
    const index =
      items.push({
        src,
        ...(alt ? { alt } : {}),
        ...(title ? { title } : {}),
        ...(key ? { key } : {}),
      }) - 1

    if (image === targetImage) {
      activeIndex = index
    }
  }

  if (!items.length) return false
  ui.openImageViewer(items, activeIndex >= 0 ? activeIndex : 0)
  return true
}

function openWorkspaceLink(href: string): boolean {
  const workspaceRoot = linkWorkspaceRoot.value
  if (!workspaceRoot) return false

  const resolved = resolveWorkspaceFileLink(href, {
    workspaceRoot,
    baseFilePath: props.sourcePath,
  })
  if (!resolved?.path) return false

  const query: Record<string, string> = {
    directory: workspaceRoot,
    filePath: resolved.path,
  }
  if (resolved.line) query.fileLine = String(resolved.line)
  if (resolved.column) query.fileColumn = String(resolved.column)
  if (resolved.anchor) query.fileAnchor = String(resolved.anchor)

  const fileName = resolved.path.split('/').filter(Boolean).pop() || String(t('nav.files'))
  void workspaceNavigation.openWorkspaceLocation('files', {
    query,
    title: fileName,
    matchKeys: ['filePath'],
  })
  return true
}

function hashString(input: string): string {
  // Small non-cryptographic hash for caching rendered diagrams.
  let h = 5381
  for (let i = 0; i < input.length; i++) {
    h = ((h << 5) + h) ^ input.charCodeAt(i)
  }
  return (h >>> 0).toString(16)
}

let mermaidObserver: IntersectionObserver | null = null
let mermaidController: AbortController | null = null

function resetMermaid() {
  mermaidObserver?.disconnect()
  mermaidObserver = null
  mermaidController?.abort()
  mermaidController = null
}

function extractMermaidDimensions(renderEl: HTMLElement): { width?: number; height?: number } {
  const svg = renderEl.querySelector('svg')
  if (!svg) return {}
  const rect = svg.getBoundingClientRect()
  if (Number.isFinite(rect.width) && rect.width > 0 && Number.isFinite(rect.height) && rect.height > 0) {
    return { width: Math.round(rect.width), height: Math.round(rect.height) }
  }
  const viewBox = svg.getAttribute('viewBox')
  if (viewBox) {
    const parts = viewBox.trim().split(/[\s,]+/).map(Number)
    if (parts.length === 4 && Number.isFinite(parts[2]) && parts[2]! > 0 && Number.isFinite(parts[3]) && parts[3]! > 0) {
      return { width: Math.round(parts[2]!), height: Math.round(parts[3]!) }
    }
  }
  const widthAttr = Number.parseFloat(svg.getAttribute('width') || '')
  const heightAttr = Number.parseFloat(svg.getAttribute('height') || '')
  if (Number.isFinite(widthAttr) && widthAttr > 0 && Number.isFinite(heightAttr) && heightAttr > 0) {
    return { width: Math.round(widthAttr), height: Math.round(heightAttr) }
  }
  return {}
}

function applyCachedMermaidToBlock(
  block: HTMLElement,
  renderEl: HTMLElement,
  hashKey: string,
  cached: MermaidCacheEntry,
) {
  if (cached.height && cached.height > 0) {
    renderEl.style.minHeight = `${cached.height}px`
  }
  renderEl.innerHTML = cached.svg
  cached.bindFunctions?.(renderEl)
  block.dataset.ocMermaidHash = hashKey
  block.dataset.ocMermaidStatus = 'rendered'
}

function hydrateMermaid(cachedOnly = false) {
  if (!cachedOnly) resetMermaid()
  const root = rootEl.value
  if (!root) return
  const blocks = Array.from(root.querySelectorAll<HTMLElement>('[data-oc-mermaidblock]'))
  if (!blocks.length) return
  const theme = document.documentElement.classList.contains('dark') ? 'dark' : 'neutral'
  const uncachedBlocks: HTMLElement[] = []

  for (const block of blocks) {
    const srcEl = block.querySelector<HTMLElement>('[data-oc-mermaid-source]')
    const renderEl = block.querySelector<HTMLElement>('[data-oc-mermaid-render]')
    if (!srcEl || !renderEl) continue
    const source = (srcEl.textContent || '').trim()
    if (!source) continue
    const hashKey = `${theme}:${hashString(source)}`
    if (block.dataset.ocMermaidHash === hashKey && block.dataset.ocMermaidStatus === 'rendered') continue
    const cached = getCachedMermaid(`${theme}:${source}`)
    if (cached) {
      applyCachedMermaidToBlock(block, renderEl, hashKey, cached)
      continue
    }
    uncachedBlocks.push(block)
  }

  if (cachedOnly || !uncachedBlocks.length) return

  const controller = new AbortController()
  mermaidController = controller

  async function renderBlock(block: HTMLElement) {
    const srcEl = block.querySelector<HTMLElement>('[data-oc-mermaid-source]')
    const renderEl = block.querySelector<HTMLElement>('[data-oc-mermaid-render]')
    if (!srcEl || !renderEl) return
    const source = (srcEl.textContent || '').trim()
    if (!source) return
    const hashKey = `${theme}:${hashString(source)}`
    if (block.dataset.ocMermaidHash === hashKey && block.dataset.ocMermaidStatus === 'rendered') return
    const cacheKey = `${theme}:${source}`
    const cached = getCachedMermaid(cacheKey)
    if (cached) {
      applyCachedMermaidToBlock(block, renderEl, hashKey, cached)
      return
    }
    block.dataset.ocMermaidStatus = 'pending'
    try {
      const out = await renderMermaid(source, theme, controller.signal)
      if (!out || controller.signal.aborted || !root?.contains(block)) return
      const svg = typeof out === 'string' ? out : out.svg
      if (!svg?.trim()) throw new Error(t('errors.markdown.mermaidEmptyOutput'))
      const bindFunctions = typeof out === 'string' ? undefined : out.bindFunctions
      renderEl.innerHTML = svg
      bindFunctions?.(renderEl)
      const dims = extractMermaidDimensions(renderEl)
      if (dims.height && dims.height > 0) {
        renderEl.style.minHeight = `${dims.height}px`
      }
      setCachedMermaid(cacheKey, { svg, width: dims.width, height: dims.height, bindFunctions })
      block.dataset.ocMermaidHash = hashKey
      block.dataset.ocMermaidStatus = 'rendered'
    } catch {
      if (!controller.signal.aborted) block.dataset.ocMermaidStatus = 'error'
    }
  }

  if (typeof IntersectionObserver === 'undefined') {
    for (const block of uncachedBlocks) void renderBlock(block)
    return
  }
  mermaidObserver = new IntersectionObserver(
    (entries, observer) => {
      for (const entry of entries) {
        if (!entry.isIntersecting || controller.signal.aborted) continue
        observer.unobserve(entry.target)
        void renderBlock(entry.target as HTMLElement)
      }
    },
    { rootMargin: '360px 0px' },
  )
  for (const block of uncachedBlocks) mermaidObserver.observe(block)
}

function scheduleHydrateMermaid() {
  if (mermaidTimer) {
    window.clearTimeout(mermaidTimer)
    mermaidTimer = null
  }
  // Hydrate any cached Mermaid SVG synchronously right away with zero flicker.
  hydrateMermaid(true)
  if (!props.stream) {
    hydrateMermaid(false)
    return
  }
  mermaidTimer = window.setTimeout(() => {
    mermaidTimer = null
    void nextTick(() => hydrateMermaid(false))
  }, 50)
}

async function handleRootClick(event: Event) {
  const target = event.target as HTMLElement | null
  if (!target) return

  const image = target.closest('img') as HTMLImageElement | null
  if (image && rootEl.value?.contains(image) && openMarkdownImagePreview(image)) {
    event.preventDefault()
    return
  }

  // Handle TOC anchor links
  const link = target.closest('a')
  if (link) {
    const href = link.getAttribute('data-oc-resource-href') || link.getAttribute('href')
    const conversation = href && appConversationLink(href, window.location.origin)
    if (conversation) {
      // Keep modifier/new-tab gestures native; a normal click opens the
      // explicit project conversation without rebinding the Bot pane.
      const mouse = event as MouseEvent
      if (mouse.metaKey || mouse.ctrlKey || mouse.shiftKey || mouse.altKey) return
      event.preventDefault()
      const url = new URL(conversation, window.location.origin)
      void workspaceNavigation.openWorkspaceLocation('chat', {
        path: url.pathname,
        query: Object.fromEntries(url.searchParams),
        hash: url.hash,
        matchKeys: ['sessionId'],
      })
      return
    }
    if (href && isAuthenticatedResourceUrl(href)) {
      event.preventDefault()
      try {
        if (link.hasAttribute('download'))
          await downloadResource(href, link.getAttribute('download') || link.textContent || 'attachment')
        else await openResource(href, link.textContent || 'attachment')
      } catch (error) {
        toasts.push('error', error instanceof Error ? error.message : String(error))
      }
      return
    }
    if (href && href.startsWith('#')) {
      event.preventDefault()
      const rawId = href.substring(1)
      if (!rawId) return

      if (scrollToAnchor(rawId)) return
      const decoded = decodeAnchorId(rawId)
      if (props.sourcePath && /^(?:L\d+(?:C\d+)?|\d+(?::\d+)?)$/i.test(decoded)) {
        // Support line-style fragments in markdown previews (e.g. #L42 / #42:3)
        // by treating them as "open current file at location".
        void openWorkspaceLink(`${props.sourcePath}#${decoded}`)
      }
      return
    }

    if (href && openWorkspaceLink(href)) {
      event.preventDefault()
      return
    }
    if (href && /^file:\/\//i.test(href)) {
      event.preventDefault()
      return
    }
  }

  const btn = target.closest?.('button[data-oc-code-action]') as HTMLButtonElement | null
  if (!btn) return
  const action = btn.getAttribute('data-oc-code-action') || ''
  const block = btn.closest?.('[data-oc-codeblock], [data-oc-mermaidblock]') as HTMLElement | null
  if (!block) return

  const source = block.querySelector<HTMLTemplateElement>('[data-oc-code-source]')?.content.textContent
  const codeEl = block.querySelector<HTMLElement>('pre code')
  if (action === 'toggle') {
    const next = block.getAttribute('data-oc-expanded') === '1' ? '0' : '1'
    if (source != null && codeEl) {
      codeEl.innerHTML = highlightCodeToHtml(next === '1' ? source : markdownCodePreview(source), block.dataset.ocLang)
    }
    if (next === '1' && btn.classList.contains('oc-md-codeblock__more')) {
      block
        .querySelector<HTMLElement>('.oc-md-codeblock__header [data-oc-code-action="toggle"]')
        ?.focus({ preventScroll: true })
    }
    block.setAttribute('data-oc-expanded', next)
    for (const toggle of block.querySelectorAll('[data-oc-code-action="toggle"]')) {
      toggle.setAttribute('aria-expanded', next === '1' ? 'true' : 'false')
    }
    return
  }

  if (action === 'copy') {
    const mermaidSrcEl = block.querySelector<HTMLElement>('[data-oc-mermaid-source]')
    const code = mermaidSrcEl?.textContent ?? source ?? codeEl?.textContent ?? ''
    const ok = await copyTextToClipboard(code)
    if (!ok) {
      toasts.push('error', t('common.copyFailed'))
      return
    }

    btn.setAttribute('data-oc-state', 'copied')
    if (copiedTimer) window.clearTimeout(copiedTimer)
    copiedTimer = window.setTimeout(() => {
      btn.removeAttribute('data-oc-state')
      copiedTimer = null
    }, 1200)
  }
}

function positiveInt(raw: unknown): number | undefined {
  const value = Number(raw)
  if (!Number.isFinite(value) || value <= 0) return undefined
  return Math.floor(value)
}

function applyRequestedAnchorReveal() {
  const anchor = String(props.revealAnchor || '').trim()
  if (!anchor) return

  const seq = positiveInt(props.revealRequestSeq) || 0
  const sourcePath = String(props.sourcePath || '').trim()
  const key = `${seq}:${sourcePath}:${anchor}`
  if (key === lastRevealAnchorKey) return

  if (scrollToAnchor(anchor)) {
    lastRevealAnchorKey = key
    return
  }

  if (sourcePath && /^(?:L\d+(?:C\d+)?|\d+(?::\d+)?)$/i.test(anchor) && openWorkspaceLink(`${sourcePath}#${anchor}`)) {
    lastRevealAnchorKey = key
  }
}

function handleResourceKeydown(event: KeyboardEvent) {
  if (!['Enter', ' '].includes(event.key) || !(event.target instanceof Element)) return
  if (!event.target.closest('a[data-oc-resource-href]')) return
  event.preventDefault()
  void handleRootClick(event)
}

onMounted(() => {
  // Event delegation: rendered markdown comes from v-html.
  rootEl.value?.addEventListener('click', handleRootClick)
  rootEl.value?.addEventListener('keydown', handleResourceKeydown)
  if (html.value.length) {
    scanToc()
    hydrateWorkspaceMedia()
    if (nearViewport.value && (!pane || pane.isVisible.value)) scheduleHydrateMermaid()
    else hydrateMermaid(true)
  }
})

watch(
  () =>
    [
      props.mode,
      props.content,
      props.references,
      props.sourcePath,
      mediaSessionId.value,
      props.stream,
      props.streamDebounceMs,
      nearViewport.value,
      !pane || pane.isVisible.value,
    ] as const,
  () => {
    if (props.mode !== 'markdown') {
      releaseMarkdownMedia(true)
      resetMermaid()
      clearTimer()
      parseController?.abort()
      if (imageObserver) {
        imageObserver.disconnect()
        imageObserver = null
      }
      html.value = []
      return
    }
    if (!nearViewport.value || (pane && !pane.isVisible.value)) {
      clearTimer()
      parseController?.abort()
      resetMermaid()
      imageObserver?.disconnect()
      // Still render synchronously if normal-sized or cached so offscreen
      // messages keep their exact layout height without plain-text swaps.
      void updateNow(false)
      return
    }
    if (!props.stream || !html.value.length) {
      clearTimer()
      void updateNow(true)
      return
    }
    // A continuous stream must repaint at a bounded rate instead of
    // postponing every render until the stream becomes quiet.
    if (timer !== null) return
    const delay = Math.max(0, Math.floor(props.streamDebounceMs || 0))
    timer = window.setTimeout(() => {
      timer = null
      void updateNow(true)
    }, delay)
  },
  { immediate: true },
)

watch(
  () => [linkWorkspaceRoot.value, directoryStore.currentDirectory, props.sourcePath, mediaSessionId.value] as const,
  () => {
    void nextTick(() => hydrateWorkspaceMedia())
  },
)

watch(
  () => [props.revealRequestSeq, props.revealAnchor, html.value] as const,
  () => {
    void nextTick(() => applyRequestedAnchorReveal())
  },
)

onBeforeUnmount(() => {
  releaseMarkdownMedia(true)
  parseController?.abort()
  releaseMarkdownStream(markdownStreamKey)
  resetMermaid()
  clearTimer()
  if (copiedTimer) {
    window.clearTimeout(copiedTimer)
    copiedTimer = null
  }
  if (mermaidTimer) {
    window.clearTimeout(mermaidTimer)
    mermaidTimer = null
  }
  if (imageObserver) {
    imageObserver.disconnect()
    imageObserver = null
  }
  rootEl.value?.removeEventListener('click', handleRootClick)
  rootEl.value?.removeEventListener('keydown', handleResourceKeydown)
})
</script>

<template>
  <div v-if="mode === 'plain'" class="whitespace-pre-wrap break-words">{{ content }}</div>
  <div v-else class="relative group">
    <!-- TOC Overlay: Absolute wrapper to ensure it doesn't take up layout space, but stays sticky -->
    <div v-if="toc.length > 0" class="absolute inset-0 pointer-events-none z-10 h-full">
      <div class="sticky top-0 flex justify-end p-2">
        <div
          class="relative pointer-events-auto transition-opacity duration-200"
          :class="[
            showToc
              ? 'opacity-100'
              : 'oc-hover-actions opacity-60 hover:opacity-100 focus-within:opacity-100 lg:opacity-0 lg:group-hover:opacity-100 lg:focus-within:opacity-100',
          ]"
          ref="tocMenuRef"
          @keydown="onTocKeydown"
          @focusout="onTocFocusout"
        >
          <button
            ref="tocTriggerRef"
            type="button"
            tabindex="0"
            class="inline-flex items-center justify-center w-8 h-8 rounded-md border border-border bg-background/80 backdrop-blur shadow-sm text-muted-foreground hover:text-foreground hover:bg-accent transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            @click="showToc = !showToc"
            :title="t('markdown.tableOfContents')"
            :aria-label="t('markdown.tableOfContents')"
            :aria-expanded="showToc"
            :aria-controls="showToc ? tocId : undefined"
            data-markdown-toc-trigger
          >
            <RiListUnordered class="w-4 h-4" />
          </button>

          <!-- TOC Dropdown -->
          <div
            v-if="showToc"
            class="absolute top-full right-0 mt-1 w-56 max-w-[80vw] max-h-80 overflow-y-auto rounded-md border border-border bg-popover shadow-lg p-1.5 z-50 text-sm origin-top-right animate-in fade-in zoom-in-95 duration-100"
          >
            <nav :id="tocId" class="flex flex-col" :aria-label="t('markdown.tableOfContents')">
              <button
                v-for="item in toc"
                :key="item.id"
                type="button"
                tabindex="0"
                data-markdown-toc-item
                class="text-left px-2 py-1.5 rounded-sm hover:bg-accent hover:text-accent-foreground truncate transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                :class="{ 'font-medium': item.level === 1 }"
                :style="{ paddingLeft: `${(item.level - 1) * 0.75 + 0.5}rem` }"
                @click="scrollToHeading(item.id)"
                :title="item.text"
              >
                {{ item.text }}
              </button>
            </nav>
          </div>
        </div>
      </div>
    </div>

    <div ref="rootEl" class="prose prose-sm max-w-none break-words">
      <template v-if="html.length"
        ><div v-for="(part, index) in html" :key="index" class="contents" data-markdown-segment v-html="part"
      /></template>
      <div v-else v-html="deferredHtml" />
    </div>
  </div>
</template>
