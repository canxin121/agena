<script setup lang="ts">
import { computed, ref, toRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RiArrowRightSLine, RiCheckLine, RiFileCopyLine, RiTerminalBoxLine } from '@remixicon/vue'

import MarkdownRenderer from '@/components/markdown/MarkdownRenderer.vue'
import CodeBlock from '@/components/ui/CodeBlock.vue'
import BrailleSpinner from '@/components/ui/BrailleSpinner.vue'
import AgenaAttachmentPreview from '@/components/chat/AgenaAttachmentPreview.vue'
import AgenaOperationPart from '@/components/chat/AgenaOperationPart.vue'
import AgenaOperationBlock from '@/components/chat/AgenaOperationBlock.vue'
import AgenaContentText from '@/components/chat/AgenaContentText.vue'
import DeferredPartBody from './DeferredPartBody.vue'
import type { ContentRef } from '@/lib/content'
import type { TranscriptDisplayPart } from '@/components/chat/messageList.types'
import { durablePartContent, transcriptPartText } from '@/pages/chat/transcriptProjection'
import {
  attachmentPresentations,
  type AttachmentPresentation,
  errorPresentation,
  noticeStatusOverride,
  parseExternalAgentCommandDisplay,
  partStatusPresentation,
  prettyJson,
  jsonArray,
  jsonRecord,
  skillPresentations,
} from '@/pages/chat/transcriptPartPresentation'
import { useExternalAgentCatalog } from '@/features/sessions/api/nativeAgentSessions'
import { formatExternalAgentLabel } from '@/types/chat'
import { workspaceAttachmentPath } from '@/lib/attachmentLinks'
import { openResource } from '@/lib/authenticatedResources'
import { useChatStore } from '@/stores/chat'
import { useDirectoryStore } from '@/stores/directory'
import { useUiStore } from '@/stores/ui'
import { useErrorPartHeadline } from '@/composables/useErrorPartHeadline'
import { formatFailureDisplay } from '@/lib/failurePresentation'

const props = defineProps<{
  part: TranscriptDisplayPart
  expanded: boolean
  collapseSignal: number
  streaming?: boolean
  sourcePath?: string
  sessionId?: string | null
  /**
   * A user message's attachments keep the 1-based position they occupy in the
   * submitted text (`[#2 image.png]`), so the row is the attachment the text
   * points at even when several files share the same name.
   */
  ordinal?: number
}>()

const emit = defineEmits<{
  (event: 'toggle'): void
  (event: 'select'): void
}>()

const { t } = useI18n()
const directory = useDirectoryStore()
const ui = useUiStore()
const chat = useChatStore()
const externalAgentCatalog = useExternalAgentCatalog()
const appDirectory = computed(() => chat.getSessionDirectory(props.sessionId) || '')
const sessionExternalAgentLabel = computed(() => {
  const agent = chat.getSessionById(props.sessionId)?.external_agent
  return agent ? formatExternalAgentLabel(agent, externalAgentCatalog.value) : ''
})
const sessionExternalAgentCommandNames = computed(() =>
  (chat.getSessionExecution(props.sessionId)?.external_agent_commands ?? []).map((command) => command.name),
)
const attachmentOpenError = ref('')
// A durable Part's kind is stable. Ordinary Markdown Parts need no clock or visibility observer.
const errorHeadline = props.part.kind === 'error' ? useErrorPartHeadline(toRef(props, 'part')) : computed(() => null)
const status = computed(
  () => errorHeadline.value?.status ?? noticeStatusOverride(props.part) ?? partStatusPresentation(props.part.status),
)
const body = computed(() => transcriptPartText(props.part.source))
const content = computed(() => durablePartContent(props.part.source))
const externalAgentCommand = computed(() =>
  props.part.kind === 'text' && props.part.role === 'user'
    ? parseExternalAgentCommandDisplay(body.value, {
        isExternalAgent: Boolean(sessionExternalAgentLabel.value),
        knownCommands: sessionExternalAgentCommandNames.value,
      })
    : null,
)
const compactionDetail = computed(() => {
  if (props.part.kind !== 'compaction') return ''
  const detail = typeof content.value.detail === 'string' ? content.value.detail.trim() : ''
  return detail && detail !== props.part.summary ? detail : ''
})
const assistantBlocks = computed(() => content.value.external_agent_document === true
  ? jsonArray(jsonRecord(props.part.source.agenaPresentation).blocks).map(jsonRecord)
  : [])
const resources = computed(() =>
  Array.isArray(content.value.resources) ? (content.value.resources as unknown as ContentRef[]) : [],
)
const attachments = computed(() => attachmentPresentations(props.part))
const skills = computed(() => skillPresentations(props.part))
const failure = computed(() => errorPresentation(props.part))
const failureDisplay = computed(() => formatFailureDisplay(failure.value.details))
const errorDetailsExpanded = ref(false)
const errorDetailsCopied = ref(false)
let errorCopyResetTimer: ReturnType<typeof setTimeout> | null = null

watch(
  () => props.collapseSignal,
  () => {
    errorDetailsExpanded.value = false
  },
)

const errorSurfaceClass = computed(() => {
  switch (status.value.tone) {
    case 'success':
      return 'border-emerald-500/25 bg-emerald-500/[0.05] text-emerald-900 dark:text-emerald-100'
    case 'warning':
      return 'border-amber-500/25 bg-amber-500/[0.06] text-amber-900 dark:text-amber-100'
    case 'pending':
      return 'border-primary/25 bg-primary/[0.05] text-foreground'
    case 'muted':
      return 'border-border/70 bg-muted/25 text-muted-foreground'
    default:
      return 'border-rose-500/25 bg-rose-500/[0.05] text-rose-900 dark:text-rose-100'
  }
})

const errorMetaToneClass = computed(() => {
  switch (status.value.tone) {
    case 'success':
      return 'text-emerald-700/80 dark:text-emerald-300/80'
    case 'warning':
      return 'text-amber-700/80 dark:text-amber-300/80'
    case 'pending':
      return 'text-muted-foreground'
    case 'muted':
      return 'text-muted-foreground/80'
    default:
      return 'text-rose-700/80 dark:text-rose-300/80'
  }
})

const errorPillClass = computed(() => {
  switch (status.value.tone) {
    case 'success':
      return 'border-emerald-500/25 bg-emerald-500/10 text-emerald-800 dark:text-emerald-200'
    case 'warning':
      return 'border-amber-500/25 bg-amber-500/10 text-amber-800 dark:text-amber-200'
    case 'pending':
      return 'border-primary/25 bg-primary/10 text-primary'
    case 'muted':
      return 'border-border/70 bg-muted/40 text-muted-foreground'
    default:
      return 'border-rose-500/25 bg-rose-500/10 text-rose-800 dark:text-rose-200'
  }
})

async function copyErrorDetails() {
  const payload = failureDisplay.value.copyText
  if (!payload) return
  try {
    await navigator.clipboard?.writeText(payload)
    errorDetailsCopied.value = true
    if (errorCopyResetTimer) clearTimeout(errorCopyResetTimer)
    errorCopyResetTimer = setTimeout(() => {
      errorDetailsCopied.value = false
    }, 1800)
  } catch {
    // Ignore clipboard rejection in restricted browser contexts.
  }
}

function toggle() {
  emit('select')
  emit('toggle')
}

async function openAttachment(attachment: AttachmentPresentation, path: string, url: string) {
  attachmentOpenError.value = ''
  if ((attachment.kind === 'image' || attachment.mime.startsWith('image/')) && url) {
    ui.openImageViewer([{ src: url, alt: attachment.label, title: attachment.label, key: attachment.key }])
    return
  }
  const dockPath = workspaceAttachmentPath(
    path,
    appDirectory.value || directory.currentDirectory || '',
    directory.currentDirectory || '',
  )
  if (dockPath) ui.requestWorkspaceDockFile(dockPath, 'open')
  else if (url) {
    try {
      await openResource(url, attachment.label)
    } catch (error) {
      attachmentOpenError.value = error instanceof Error ? error.message : String(error)
    }
  }
}
</script>

<template>
  <AgenaOperationPart
    v-if="part.kind === 'operation'"
    :part="part"
    :expanded="expanded"
    :collapse-signal="collapseSignal"
    :session-id="sessionId"
    @toggle="$emit('toggle')"
    @select="$emit('select')"
  />

  <div
    v-else-if="part.kind === 'text'"
    class="transcript-content py-0.5 text-sm leading-snug"
    :class="part.role === 'user' ? 'border-primary/35' : ''"
  >
    <div v-if="externalAgentCommand" class="space-y-1.5" data-external-agent-command>
      <div class="inline-flex max-w-full flex-wrap items-center gap-1.5">
        <span
          class="inline-flex items-center gap-1 rounded-md border border-primary/30 bg-primary/10 px-2 py-0.5 font-mono text-xs font-semibold text-primary"
          data-external-agent-command-name
        >
          <RiTerminalBoxLine class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          {{ externalAgentCommand.command }}
        </span>
        <span
          v-if="sessionExternalAgentLabel"
          class="rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-tight text-emerald-700 dark:text-emerald-300"
        >
          {{ sessionExternalAgentLabel }}
        </span>
      </div>
      <MarkdownRenderer
        v-if="externalAgentCommand.args"
        :content="externalAgentCommand.args"
        mode="markdown"
        :stream="false"
        :source-path="sourcePath || ''"
        :allow-inline-ui="false"
      />
    </div>
    <MarkdownRenderer
      v-else
      :content="body"
      mode="markdown"
      :stream="Boolean(streaming)"
      :source-path="sourcePath || ''"
      :allow-inline-ui="part.role === 'assistant'"
      :inline-documents="part.source.agenaInlineUi"
      :inline-session-id="sessionId || ''"
    />
  </div>

  <div v-else-if="part.kind === 'lifecycle'" class="flex min-w-0 items-baseline gap-2 py-1 px-1">
    <span
      class="w-3 shrink-0 text-center font-mono text-xs"
      :class="{
        'text-primary': status.tone === 'pending',
        'text-emerald-600 dark:text-emerald-400': status.tone === 'success',
        'text-amber-600 dark:text-amber-400': status.tone === 'warning',
        'text-rose-600 dark:text-rose-400': status.tone === 'danger',
        'text-muted-foreground': status.tone === 'muted',
      }"
      :title="status.label"
      aria-hidden="true"
    >
      <BrailleSpinner v-if="status.spinning" />
      <template v-else>{{ status.icon }}</template>
    </span>
    <span class="text-[13px] font-semibold" :class="status.tone === 'danger' ? 'text-rose-700 dark:text-rose-300' : ''">
      {{ part.title }}
    </span>
  </div>

  <div v-else class="min-w-0">
    <button
      tabindex="0"
      type="button"
      class="group/headline flex min-h-7 w-full min-w-0 items-center gap-2 rounded-md px-1.5 py-0.5 text-left outline-none hover:bg-muted/35 focus-visible:ring-1 focus-visible:ring-ring/50"
      :aria-expanded="expanded"
      data-transcript-vim-toggle="true"
      @click="toggle"
      @focus="$emit('select')"
    >
      <RiArrowRightSLine
        class="h-5 w-5 shrink-0 text-muted-foreground"
        :class="expanded ? 'rotate-90' : ''"
        aria-hidden="true"
        data-part-disclosure-icon
      />
      <span
        class="w-3 shrink-0 text-center font-mono text-xs"
        :class="{
          'text-primary': status.tone === 'pending',
          'text-emerald-600 dark:text-emerald-400': status.tone === 'success',
          'text-amber-600 dark:text-amber-400': status.tone === 'warning',
          'text-rose-600 dark:text-rose-400': status.tone === 'danger',
          'text-muted-foreground': status.tone === 'muted',
        }"
        :title="status.label"
        aria-hidden="true"
      >
        <BrailleSpinner v-if="status.spinning" />
        <template v-else>{{ status.icon }}</template>
      </span>
      <span
        v-if="ordinal"
        class="shrink-0 rounded bg-muted/60 px-1 font-mono text-[11px] text-muted-foreground"
        data-part-ordinal="true"
        >#{{ ordinal }}</span
      >
      <span v-if="errorHeadline" class="min-w-0 flex-1 py-0.5" data-error-part-headline>
        <span class="flex min-w-0 items-baseline gap-2">
          <span
            class="shrink-0 text-[13px] font-semibold"
            :class="{
              'text-amber-700 dark:text-amber-300': status.tone === 'warning',
              'text-primary': status.tone === 'pending',
              'text-emerald-700 dark:text-emerald-300': status.tone === 'success',
              'text-rose-700 dark:text-rose-300': status.tone === 'danger',
              'text-muted-foreground': status.tone === 'muted',
            }"
            >{{ errorHeadline.title }}</span
          >
          <span
            v-if="!expanded && errorHeadline.message"
            class="min-w-0 truncate text-xs text-muted-foreground"
            :title="errorHeadline.message"
          >{{ errorHeadline.message }}</span>
        </span>
        <span
          v-if="errorHeadline.progress"
          class="mt-0.5 flex flex-wrap items-baseline gap-x-2 gap-y-0.5 text-xs leading-relaxed"
          data-error-part-progress
        >
          <span class="shrink-0 font-medium tabular-nums">{{ errorHeadline.progress }}</span>
          <span v-if="errorHeadline.timing" class="text-muted-foreground tabular-nums">{{ errorHeadline.timing }}</span>
          <span v-if="errorHeadline.scheduledAt" class="text-muted-foreground/70 tabular-nums">{{
            errorHeadline.scheduledAt
          }}</span>
        </span>
      </span>
      <span
        v-else
        class="min-w-0 flex-1 truncate text-[13px] font-semibold"
        :class="part.kind === 'error' ? 'text-rose-700 dark:text-rose-300' : ''"
        >{{ part.title }}</span
      >
      <span
        v-if="!errorHeadline && !expanded && part.summary"
        class="min-w-0 max-w-[60%] truncate text-xs text-muted-foreground"
        >· {{ part.summary }}</span
      >
    </button>

    <DeferredPartBody
      :active="expanded"
      class="transcript-content bg-muted/[0.08]"
      :class="part.role === 'user' || (part.kind === 'notice' && content.kind === 'external_agent_steer') ? 'border-primary/35' : ''"
    >
      <div v-if="assistantBlocks.length" class="space-y-2 py-0.5 text-sm leading-snug">
        <template v-for="(block, index) in assistantBlocks" :key="String(block.id ?? index)">
          <MarkdownRenderer
            v-if="block.type === 'markdown' && part.kind !== 'reasoning'"
            :content="String(block.text ?? '')"
            mode="markdown"
            :stream="Boolean(streaming)"
            :source-path="sourcePath || ''"
            :allow-inline-ui="true"
            :inline-documents="part.source.agenaInlineUi"
            :inline-session-id="sessionId || ''"
          />
          <pre
            v-else-if="block.type === 'markdown'"
            class="overflow-x-auto whitespace-pre-wrap break-words font-mono text-xs text-muted-foreground"
          >{{ block.text }}</pre>
          <AgenaOperationBlock v-else :block="block" :session-id="sessionId" />
        </template>
      </div>

      <div v-else-if="part.kind === 'answer' || part.kind === 'text_segment'" class="py-0.5 text-sm leading-snug">
        <template v-if="resources.length && sessionId">
          <AgenaContentText
            v-for="resource in resources"
            :key="resource.resource_id"
            :resource="resource"
            :session-id="sessionId"
            :source-path="sourcePath"
            :allow-inline-ui="part.role === 'assistant'"
          />
        </template>
        <MarkdownRenderer
          v-if="body || !resources.length"
          :content="body"
          mode="markdown"
          :stream="Boolean(streaming)"
          :source-path="sourcePath || ''"
          :allow-inline-ui="part.role === 'assistant'"
          :inline-documents="part.source.agenaInlineUi"
          :inline-session-id="sessionId || ''"
        />
      </div>

      <div v-else-if="part.kind === 'reasoning' && resources.length && sessionId" class="py-1">
        <AgenaContentText
          v-for="resource in resources"
          :key="resource.resource_id"
          :resource="resource"
          :session-id="sessionId"
          plain
        />
      </div>
      <pre
        v-else-if="part.kind === 'reasoning'"
        class="overflow-x-auto whitespace-pre-wrap break-words py-0.5 font-mono text-xs leading-snug text-muted-foreground"
        >{{ body }}</pre
      >

      <div v-else-if="part.kind === 'resource'" class="space-y-2 py-1">
        <p v-if="attachmentOpenError" class="text-xs text-destructive" role="alert">{{ attachmentOpenError }}</p>
        <AgenaAttachmentPreview
          v-for="attachment in attachments"
          :key="attachment.key"
          :attachment="attachment"
          :session-id="sessionId"
          :workspace-root="appDirectory || String(directory.currentDirectory || '')"
          @open="(path, url) => openAttachment(attachment, path, url)"
        />
      </div>

      <div v-else-if="part.kind === 'skill'" class="divide-y divide-border/50 py-1">
        <section v-for="entry in skills" :key="entry.name" class="py-2 first:pt-1 last:pb-1">
          <div class="font-mono text-xs font-semibold">{{ entry.name }}</div>
          <div v-if="entry.description" class="mt-1 text-xs text-muted-foreground">{{ entry.description }}</div>
          <div v-if="entry.source || entry.contentHash" class="mt-2 font-mono text-[10px] text-muted-foreground">
            {{ [entry.source, entry.contentHash].filter(Boolean).join(' · ') }}
          </div>
        </section>
      </div>

      <div
        v-else-if="part.kind === 'error'"
        class="my-1 space-y-2.5 rounded-md border px-3 py-2.5 text-[13px] leading-relaxed"
        :class="errorSurfaceClass"
        data-error-part-card
      >
        <div v-if="errorHeadline?.message" class="whitespace-pre-wrap break-words font-medium">
          {{ errorHeadline.message }}
        </div>

        <div
          v-if="failureDisplay.suggestedAction || failureDisplay.retryHint || (failureDisplay.isUnexpected && failureDisplay.referenceId)"
          class="flex flex-wrap items-center gap-1.5 text-xs"
          data-error-part-guidance
        >
          <span
            v-if="failureDisplay.suggestedAction"
            class="inline-flex max-w-full items-center gap-1 rounded-md border px-2 py-0.5 font-medium"
            :class="errorPillClass"
            data-error-part-recovery
          >
            <span class="opacity-75">{{ t('chat.failure.suggestedAction') }}:</span>
            <span class="break-words">{{ failureDisplay.suggestedAction }}</span>
          </span>
          <span
            v-if="failureDisplay.retryHint"
            class="inline-flex max-w-full items-center gap-1 rounded-md border border-border/60 bg-background/60 px-2 py-0.5 text-muted-foreground"
            data-error-part-retry
          >
            <span class="opacity-80">{{ t('chat.failure.retryGuidance') }}:</span>
            <span class="break-words text-foreground/85">{{ failureDisplay.retryHint }}</span>
          </span>
          <span
            v-if="failureDisplay.isUnexpected && failureDisplay.referenceId"
            class="inline-flex max-w-full items-center gap-1 rounded-md border border-border/60 bg-background/60 px-2 py-0.5 font-mono text-[11px] text-muted-foreground"
            data-error-part-reference
          >
            <span class="font-sans">{{ t('chat.failure.referenceLabel') }}:</span>
            <span class="break-all">{{ failureDisplay.referenceId }}</span>
          </span>
        </div>

        <div
          v-if="failureDisplay.technicalFacts.length"
          class="border-t border-current/10 pt-1.5"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <button
              tabindex="0"
              type="button"
              class="part-disclosure !py-0.5 text-xs"
              :class="errorMetaToneClass"
              :aria-expanded="errorDetailsExpanded"
              data-error-details-toggle
              @click="errorDetailsExpanded = !errorDetailsExpanded"
            >
              <RiArrowRightSLine
                class="h-4 w-4 shrink-0 transition-transform"
                :class="errorDetailsExpanded ? 'rotate-90' : ''"
                aria-hidden="true"
              />
              {{ t('chat.failure.detailsLabel') }}
            </button>
            <button
              tabindex="0"
              type="button"
              class="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] transition-colors hover:bg-background/60"
              :class="errorMetaToneClass"
              data-error-details-copy
              @click="copyErrorDetails"
            >
              <RiCheckLine v-if="errorDetailsCopied" class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              <RiFileCopyLine v-else class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
              <span>{{ t(errorDetailsCopied ? 'chat.failure.copiedDetails' : 'chat.failure.copyDetails') }}</span>
            </button>
          </div>
          <dl
            v-if="errorDetailsExpanded"
            class="mt-2 grid grid-cols-[max-content_minmax(0,1fr)] gap-x-3 gap-y-1 rounded bg-background/55 px-2.5 py-2 text-xs"
            data-error-details
          >
            <template v-for="fact in failureDisplay.technicalFacts" :key="fact.key">
              <dt class="text-[11px]" :class="errorMetaToneClass">{{ fact.label }}</dt>
              <dd
                class="min-w-0 break-words text-[11px]"
                :class="fact.mono ? 'font-mono' : ''"
              >{{ fact.value }}</dd>
            </template>
          </dl>
        </div>
      </div>

      <div v-else-if="part.kind === 'compaction'" class="space-y-1.5 py-1 text-sm">
        <!-- The checkpoint summary is a content resource, exactly like an
             answer body, so it renders through the same reader. Reading only
             `summary` left the expanded part empty. -->
        <template v-if="resources.length && sessionId">
          <AgenaContentText
            v-for="resource in resources"
            :key="resource.resource_id"
            :resource="resource"
            :session-id="sessionId"
            :source-path="sourcePath"
            plain
          />
        </template>
        <MarkdownRenderer
          v-else-if="part.summary"
          :content="part.summary"
          mode="markdown"
          :stream="false"
          :source-path="sourcePath || ''"
        />
        <p v-if="compactionDetail" class="whitespace-pre-wrap break-words text-xs text-rose-700 dark:text-rose-300">
          {{ compactionDetail }}
        </p>
      </div>

      <div v-else-if="part.kind === 'notice'" class="py-1 text-sm">
        <MarkdownRenderer
          :content="String(content.detail || content.message || content.body || content.summary || part.summary || '')"
          mode="markdown"
          :stream="false"
        />
      </div>

      <!-- Starting the context over has no body: the earlier turns were kept,
           only the model stops reading them. -->
      <div v-else-if="part.kind === 'context_cleared'" class="py-1 text-sm text-muted-foreground">
        {{ part.summary }}
      </div>

      <CodeBlock v-else :code="prettyJson(content)" lang="json" compact />
    </DeferredPartBody>
  </div>
</template>
