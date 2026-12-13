<script setup lang="ts">
import { computed } from 'vue'
import Markdown from '@/components/Markdown.vue'
import InlineReference from '@/features/inlineUi/InlineReference.vue'
import { splitInlineReferences, inlineMarkdownReferences, mergeInlineReferences } from '@/features/inlineUi/references'
import InlineHtmlPreviewCard from './InlineHtmlPreviewCard.vue'
import { splitHtmlPreviewSegments, type HtmlPreviewDirective } from './htmlInlinePreview'

type RenderSegment =
  | { kind: 'markdown'; key: string; content: string }
  | { kind: 'reference'; key: string; reference: string }
  | { kind: 'pending-reference'; key: string }
  | { kind: 'html-snippet'; key: string; lang: 'html' | 'htm'; code: string; title?: string; height?: number }
  | {
      kind: 'workspace-preview'
      key: string
      directive: HtmlPreviewDirective
      raw: string
      lang: 'agena-preview' | 'html-preview'
    }

const props = withDefaults(
  defineProps<{
    content: string
    mode?: 'markdown' | 'plain'
    stream?: boolean
    streamDebounceMs?: number
    sourcePath?: string
    revealAnchor?: string
    revealRequestSeq?: number
    allowInlineUi?: boolean
    inlineDocuments?: unknown
    inlineSessionId?: string
  }>(),
  {
    mode: 'markdown',
    stream: false,
    streamDebounceMs: 60,
    sourcePath: '',
    revealAnchor: '',
    revealRequestSeq: 0,
    allowInlineUi: false,
    inlineDocuments: null,
    inlineSessionId: '',
  },
)
const documents = computed(() => mergeInlineReferences(null, props.inlineDocuments))
const segments = computed<RenderSegment[]>(() => {
  if (props.mode === 'plain') {
    return [{ kind: 'markdown', key: 'text:0', content: props.content }]
  }
  const baseSegments = props.allowInlineUi
    ? splitInlineReferences(props.content, props.stream)
    : [{ kind: 'markdown' as const, key: 'text:0', content: props.content }]

  const out: RenderSegment[] = []
  for (const seg of baseSegments) {
    if (seg.kind !== 'markdown') {
      out.push(seg)
      continue
    }
    const htmlSegments = splitHtmlPreviewSegments(seg.content, props.stream)
    if (htmlSegments.length === 1 && htmlSegments[0]!.kind === 'markdown') {
      out.push(seg)
      continue
    }
    for (const sub of htmlSegments) {
      out.push({ ...sub, key: `${seg.key}:${sub.key}` })
    }
  }
  return out
})
const hasEmbeddedBlocks = computed(() => segments.value.some((seg) => seg.kind !== 'markdown'))
const references = computed(() =>
  props.mode !== 'plain' && hasEmbeddedBlocks.value ? inlineMarkdownReferences(props.content) : undefined,
)
</script>

<template>
  <div class="min-w-0">
    <template v-for="segment in segments" :key="segment.key">
      <InlineReference
        v-if="segment.kind === 'reference'"
        :reference="segment.reference"
        :session-id="inlineSessionId"
        :documents="documents"
      />
      <span v-else-if="segment.kind === 'pending-reference'" aria-hidden="true" data-inline-reference-pending />
      <InlineHtmlPreviewCard
        v-else-if="segment.kind === 'html-snippet'"
        kind="html-snippet"
        :code="segment.code"
        :lang="segment.lang"
        :title="segment.title"
        :height="segment.height"
      />
      <InlineHtmlPreviewCard
        v-else-if="segment.kind === 'workspace-preview'"
        kind="workspace-preview"
        :code="segment.raw"
        :lang="segment.lang"
        :directive="segment.directive"
      />
      <Markdown
        v-else
        :content="segment.content"
        :references="references"
        :mode="mode"
        :stream="stream"
        :stream-debounce-ms="streamDebounceMs"
        :source-path="sourcePath"
        :session-id="inlineSessionId"
        :reveal-anchor="revealAnchor"
        :reveal-request-seq="revealRequestSeq"
      />
    </template>
  </div>
</template>
