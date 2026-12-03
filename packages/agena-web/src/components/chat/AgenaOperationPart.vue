<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { RiArrowRightSLine, RiRefreshLine } from '@remixicon/vue'

import MarkdownRenderer from '@/components/markdown/MarkdownRenderer.vue'
import CodeBlock from '@/components/ui/CodeBlock.vue'
import AgenaInteractionPart from '@/components/chat/AgenaInteractionPart.vue'
import AgenaContentOutput from '@/components/chat/AgenaContentOutput.vue'
import AgenaOperationBlock from '@/components/chat/AgenaOperationBlock.vue'
import PartLoadingIndicator from '@/components/chat/PartLoadingIndicator.vue'
import BrailleSpinner from '@/components/ui/BrailleSpinner.vue'
import McpAppCard from '@/features/mcpApps/McpAppCard.vue'
import DeferredPartBody from './DeferredPartBody.vue'
import type { TranscriptDisplayPart } from '@/components/chat/messageList.types'
import type { ContentRef } from '@/lib/content'
import {
  jsonArray,
  jsonRecord,
  operationBodyBlocks,
  operationCommandMarkdown,
  operationInput,
  operationPresentation,
  operationPresentationBlocks,
  partStatusPresentation,
  prettyJson,
  stringValue,
  structuredValueMarkdown,
  type OperationViewBlock,
} from '@/pages/chat/transcriptPartPresentation'
import { toolDetailSections, useOperationSections } from '@/composables/useOperationSections'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import { formatDurationMs } from '@/lib/usagePerformance'
import { interactionText } from '@/pages/chat/interactionText'
import type { ToolDetailSection } from '@/stores/chat/api'

const props = defineProps<{
  part: TranscriptDisplayPart
  expanded: boolean
  collapseSignal: number
  sessionId?: string | null
}>()

const emit = defineEmits<{
  (event: 'toggle'): void
  (event: 'select'): void
}>()

const { locale, t } = useI18n()
const pane = useWorkspacePaneContext()
const {
  detailsExpanded,
  sectionValue,
  sectionHasValue,
  sectionLoading,
  sectionError,
  sectionPending,
  sectionExpanded,
  loadSection,
  toggleSection,
  toggleDetails,
} = useOperationSections(props)
const status = computed(() => partStatusPresentation(props.part.status))
const presentation = computed(() => sectionValue('presentation'))
const operation = computed((previous: ReturnType<typeof operationPresentation> | undefined) => {
  if (pane && !pane.isVisible.value && previous) return previous
  return operationPresentation(props.part, presentation.value)
})
const subject = computed(() => (operation.value.userInputs.length && operation.value.toolName) || operation.value.title)
const collapsedPreview = computed(() => {
  const { outcome, summary, userInputs } = operation.value
  const first = userInputs[0]
  const preview = outcome
    ? outcome.reason.split(/[\r\n]/, 1)[0]
    : interactionText(first?.kind || '', first?.questions[0]?.question || first?.title || summary, t)
  return preview && preview !== subject.value ? preview : ''
})
const outcomeReason = computed(() => operation.value.outcome?.reason)
const hasUserInputs = computed(() => operation.value.userInputs.length > 0)
const preparedBlocks = computed((previous: ReturnType<typeof operationPresentationBlocks> | undefined) => {
  if (pane && !pane.isVisible.value && previous) return previous
  return operationPresentationBlocks(presentation.value)
})
const attachmentDescriptors = computed(() => {
  // List snapshots already carry attachments even when Output is deferred.
  const output = jsonRecord(jsonRecord(props.part.source.agenaContent).output)
  return output.attachments ?? jsonRecord(sectionValue('output')).attachments
})
const operationBlocks = computed(() =>
  props.expanded
    ? operationBodyBlocks(preparedBlocks.value, attachmentDescriptors.value, outcomeReason.value, hasUserInputs.value)
    : [],
)
const isMcpAppBlock = ({ block }: OperationViewBlock) => block.type === 'custom' && block.kind === 'mcp_app'
const hasMcpApp = computed(() => operationBlocks.value.some(isMcpAppBlock))
const presentationBlocks = computed(() => operationBlocks.value.filter((block) => !isMcpAppBlock(block)))
const canOpenMcpApp = computed(() =>
  Boolean(props.sessionId && props.sessionId === String(props.part.source.originSessionId)),
)
const input = computed(() => operationInput(sectionValue('input')))
const inputMarkdown = computed(() => (input.value === null ? '' : structuredValueMarkdown(input.value)))
const commandMarkdown = computed(() =>
  props.expanded ? operationCommandMarkdown(input.value, presentationBlocks.value) : '',
)
const unpresentedContentResources = computed<ContentRef[]>(() => {
  if (!props.expanded || !props.sessionId) return []
  const content = jsonRecord(props.part.source.agenaContent)
  const alreadyPresented = new Set(
    presentationBlocks.value
      .filter(({ block }) => block.type === 'content')
      .map(({ block }) => stringValue(jsonRecord(block.resource).resource_id))
      .filter(Boolean),
  )
  return jsonArray(content.resources).flatMap((raw) => {
    const resource = jsonRecord(raw)
    const resourceId = stringValue(resource.resource_id)
    const kind = stringValue(resource.kind)
    if (!resourceId || alreadyPresented.has(resourceId) || !['text', 'log', 'terminal'].includes(kind)) return []
    return [{ resource_id: resourceId, kind: kind as ContentRef['kind'] }]
  })
})
const showSummary = computed(() =>
  Boolean(
    operation.value.summary &&
    operation.value.summary !== subject.value &&
    !operation.value.outcome &&
    !hasUserInputs.value &&
    !operation.value.permissions.length &&
    !commandMarkdown.value &&
    !presentationBlocks.value.length &&
    !unpresentedContentResources.value.length &&
    !hasMcpApp.value,
  ),
)

function selectDetails() {
  emit('select')
  toggleDetails()
}

function selectSection(section: ToolDetailSection) {
  emit('select')
  return toggleSection(section)
}

function toggleOuter() {
  emit('select')
  emit('toggle')
}
</script>

<template>
  <div class="@container min-w-0">
    <button
      tabindex="0"
      type="button"
      class="group/headline flex min-h-7 w-full min-w-0 items-center gap-2 rounded-md px-1.5 py-0.5 text-left outline-none hover:bg-muted/35 focus-visible:ring-1 focus-visible:ring-ring/50"
      :aria-expanded="expanded"
      data-transcript-vim-toggle="true"
      @click="toggleOuter"
      @focus="$emit('select')"
    >
      <RiArrowRightSLine
        class="h-5 w-5 shrink-0 text-muted-foreground"
        :class="expanded ? 'rotate-90' : ''"
        aria-hidden="true"
        data-part-disclosure-icon
      />
      <span
        v-if="status.icon"
        class="w-3 shrink-0 text-center font-mono text-xs"
        :class="{
          'text-primary': status.tone === 'pending',
          'text-emerald-600 dark:text-emerald-400': status.tone === 'success',
          'text-amber-600 dark:text-amber-400': status.tone === 'warning',
          'text-rose-600 dark:text-rose-400': status.tone === 'danger',
          'text-muted-foreground': status.tone === 'muted',
        }"
        role="img"
        :aria-label="status.label"
        :title="status.label"
      >
        <BrailleSpinner v-if="status.spinning" />
        <template v-else>{{ status.icon }}</template>
      </span>
      <span
        class="min-w-0 truncate text-[13px] font-semibold"
        :class="!expanded && collapsedPreview ? 'max-w-[55%]' : 'flex-1'"
        >{{ subject }}</span
      >
      <span
        v-if="!expanded && collapsedPreview"
        class="min-w-0 flex-1 truncate text-xs text-muted-foreground"
        :title="collapsedPreview"
      >
        <span aria-hidden="true">·</span> {{ collapsedPreview }}
      </span>
      <span
        v-if="operation.durationMs !== null"
        class="hidden max-w-[18%] shrink-0 truncate font-mono text-[10px] text-muted-foreground/70 @min-[26rem]:inline"
      >
        {{ formatDurationMs(operation.durationMs, locale) }}
      </span>
    </button>

    <DeferredPartBody :active="expanded" class="transcript-content bg-muted/[0.08]">
      <div v-if="operation.userInputs.length" class="space-y-2 py-0.5 text-sm">
        <AgenaInteractionPart
          v-for="interaction in operation.userInputs"
          :key="interaction.requestId || interaction.title"
          :interaction="interaction"
          :session-id="sessionId"
        />
      </div>

      <section v-if="operation.permissions.length" class="space-y-2 py-0.5 text-sm">
        <AgenaInteractionPart
          v-for="permission in operation.permissions"
          :key="permission.requestId || `${permission.action}:${permission.outcome.kind}`"
          :permission="permission"
          :session-id="sessionId"
        />
      </section>

      <section
        v-if="operation.outcome"
        class="py-1.5 text-xs"
        :class="status.tone === 'danger' ? 'text-rose-700 dark:text-rose-300' : 'text-foreground'"
        data-tool-error
      >
        <div class="font-semibold">
          {{ t(status.tone === 'danger' ? 'chat.activityLog.errorBand' : 'chat.toolDetails.outcome') }}
        </div>
        <p class="mt-1 whitespace-pre-wrap break-words leading-snug">{{ operation.outcome.reason }}</p>
      </section>

      <div
        v-if="
          commandMarkdown || showSummary || presentationBlocks.length || unpresentedContentResources.length || hasMcpApp
        "
        class="space-y-1 py-0.5"
        data-tool-presentation
      >
        <AgenaContentOutput
          v-for="resource in unpresentedContentResources"
          :key="resource.resource_id"
          :resource="resource"
          :session-id="String(sessionId)"
          data-operation-content-output
        />
        <MarkdownRenderer v-if="commandMarkdown" :content="commandMarkdown" mode="markdown" :stream="false" />
        <MarkdownRenderer v-if="showSummary" :content="operation.summary" mode="markdown" :stream="status.spinning" />
        <AgenaOperationBlock
          v-for="({ block, diffFiles, attachment }, index) in presentationBlocks"
          :key="String(block.id || `${block.type || 'block'}:${index}`)"
          :block="block"
          :diff-files="diffFiles"
          :attachment="attachment"
          :stream="status.spinning"
          :session-id="sessionId"
          :owner-session-id="part.source.originSessionId"
        />
        <template v-if="expanded && hasMcpApp">
          <McpAppCard
            v-if="canOpenMcpApp && sessionId && (!pane || pane.isVisible.value)"
            :key="`${sessionId}:${part.id}`"
            :session-id="sessionId"
            :part-id="part.id"
          />
          <p v-else-if="!canOpenMcpApp" class="py-1 text-xs text-muted-foreground">
            {{ t('chat.mcpApp.unavailable') }}
          </p>
        </template>
      </div>

      <button
        tabindex="0"
        type="button"
        class="part-disclosure my-1"
        :aria-expanded="detailsExpanded"
        data-tool-details-toggle
        @click="selectDetails"
      >
        <RiArrowRightSLine :class="detailsExpanded ? 'rotate-90' : ''" aria-hidden="true" />
        {{ t('chat.toolDetails.label') }}
      </button>
      <div v-if="detailsExpanded" class="min-w-0 space-y-0.5 pl-3" data-tool-details>
        <CodeBlock
          v-if="operation.outcome?.details"
          :code="prettyJson(operation.outcome.details)"
          lang="json"
          compact
          data-tool-error-details
        />
        <section v-for="section in toolDetailSections" :key="section" class="min-w-0">
          <button
            tabindex="0"
            type="button"
            class="part-disclosure"
            :aria-expanded="sectionExpanded(section)"
            :aria-busy="sectionPending(section)"
            :data-tool-detail-section="section"
            @click="selectSection(section)"
          >
            <RiArrowRightSLine
              class="h-4 w-4 shrink-0"
              :class="sectionExpanded(section) ? 'rotate-90' : ''"
              aria-hidden="true"
            />
            <span class="min-w-0 truncate">{{ t(`chat.toolDetails.${section}`) }}</span>
            <PartLoadingIndicator v-if="sectionPending(section)" />
          </button>

          <div v-if="sectionExpanded(section)" class="min-w-0 pl-3 pt-1" :aria-busy="sectionPending(section)">
            <div v-if="sectionError(section)" role="alert" class="interaction-width space-y-1 py-1 text-xs">
              <p class="break-words text-destructive">{{ sectionError(section) }}</p>
              <button
                tabindex="0"
                type="button"
                class="part-action"
                :disabled="sectionLoading(section)"
                @click="loadSection(section)"
              >
                <RiRefreshLine aria-hidden="true" />
                {{ t('common.retry') }}
              </button>
            </div>
            <div
              v-if="sectionPending(section) && !sectionHasValue(section)"
              class="space-y-2 py-2"
              aria-hidden="true"
              data-part-loading-placeholder
            >
              <div class="h-3 w-3/4 animate-pulse rounded bg-muted" />
              <div class="h-3 w-1/2 animate-pulse rounded bg-muted" />
            </div>
            <template v-else-if="sectionError(section) && !sectionHasValue(section)" />
            <template v-else-if="section === 'input'">
              <MarkdownRenderer v-if="inputMarkdown" :content="inputMarkdown" mode="markdown" :stream="false" />
              <CodeBlock v-else :code="prettyJson(input || {})" lang="json" compact />
            </template>

            <CodeBlock
              v-else
              :code="prettyJson(sectionValue(section) ?? (section === 'metadata' ? {} : null))"
              lang="json"
              compact
            />
          </div>
        </section>
      </div>
    </DeferredPartBody>
  </div>
</template>
