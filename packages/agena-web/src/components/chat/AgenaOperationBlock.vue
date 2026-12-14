<script setup lang="ts">
import { computed, inject, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RiCheckLine, RiClipboardLine, RiGitBranchLine, RiGlobalLine } from '@remixicon/vue'

import MarkdownRenderer from '@/components/markdown/MarkdownRenderer.vue'
import CodeBlock from '@/components/ui/CodeBlock.vue'
import AgenaDiffBlock from '@/components/chat/AgenaDiffBlock.vue'
import AgenaContentOutput from '@/components/chat/AgenaContentOutput.vue'
import AgenaAttachmentPreview from '@/components/chat/AgenaAttachmentPreview.vue'
import AgenaResourceLink from '@/components/chat/AgenaResourceLink.vue'
import ProcessControls from '@/components/chat/ProcessControls.vue'
import Button from '@/components/ui/Button.vue'
import { openBrowserKey } from '@/features/browser/api'
import { useBrowserCopy } from '@/features/browser/copy'
import { useChatStore } from '@/stores/chat'
import { workspaceAttachmentPath } from '@/lib/attachmentLinks'
import { openResource } from '@/lib/authenticatedResources'
import { copyTextToClipboard } from '@/lib/clipboard'
import { formatNumber } from '@/i18n/intl'
import { useDirectoryStore } from '@/stores/directory'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore } from '@/stores/ui'
import type { ContentFormat, ContentRef } from '@/lib/content'
import type { DiffFile } from '@/pages/chat/transcriptDiff'
import {
  jsonArray,
  fencedCodeBlock,
  jsonRecord,
  prettyJson,
  resolveAgentSessionBlock,
  stringValue,
  operationAttachmentPresentation,
  type AttachmentPresentation,
  type JsonRecord,
} from '@/pages/chat/transcriptPartPresentation'
import type { JsonValue } from '@/types/json'

const props = defineProps<{
  block: JsonRecord
  diffFiles?: readonly DiffFile[]
  attachment?: AttachmentPresentation
  stream?: boolean
  sessionId?: string | null
  ownerSessionId?: number
}>()
const { t } = useI18n()
const browserCopy = useBrowserCopy()
const openBrowser = inject(openBrowserKey, undefined)
const chat = useChatStore()
const directory = useDirectoryStore()
const ui = useUiStore()
const toasts = useToastsStore()
const mediaAttachment = computed(() => props.attachment ?? operationAttachmentPresentation(props.block))
const workspaceRoot = computed(() => chat.getSessionDirectory(props.sessionId) || directory.currentDirectory || '')
const mediaOpenError = ref('')

async function openMedia(path: string, url: string) {
  mediaOpenError.value = ''
  const attachment = mediaAttachment.value
  if ((attachment?.kind === 'image' || attachment?.mime.startsWith('image/')) && url) {
    ui.openImageViewer([{ src: url, alt: attachment.label, title: attachment.label, key: attachment.key }])
  } else {
    const dockPath = workspaceAttachmentPath(path, workspaceRoot.value, directory.currentDirectory || '')
    if (dockPath) ui.requestWorkspaceDockFile(dockPath, 'open')
    else if (url) {
      try {
        await openResource(url, attachment?.label)
      } catch (error) {
        mediaOpenError.value = error instanceof Error ? error.message : String(error)
      }
    }
  }
}

const contentResource = computed(() => jsonRecord(props.block.resource) as unknown as ContentRef)
const contentFormat = computed(
  () =>
    (['markdown', 'code', 'diff', 'json'].includes(stringValue(props.block.format))
      ? stringValue(props.block.format)
      : 'plain') as ContentFormat,
)

const kind = computed(() => stringValue(props.block.type) || 'unknown')
const nativePart = computed(() => !props.ownerSessionId || String(props.ownerSessionId) === props.sessionId)
const processId = computed(() => stringValue(props.block.process_id))
const agentSession = computed(() => resolveAgentSessionBlock(props.block))
const agentSessionId = computed(() => agentSession.value.navigableSessionId)
const agentSessionFallbackId = computed(() => agentSession.value.fallbackSessionId)
const agentSessionLabel = computed(() => agentSession.value.label)
const browserPageId = computed(() => stringValue(props.block.page_id))
const unavailableResource = computed(() => {
  switch (kind.value) {
    case 'content':
      return t('chat.toolDetails.output')
    case 'shell_process':
      return t('chat.operations.process')
    case 'agent_session':
      return t('chat.operations.agent')
    case 'browser_page':
      return t('chat.toolDetails.browserPage')
    default:
      return ''
  }
})
const rawText = (value: unknown) => (typeof value === 'string' ? value : '')
const bodyText = computed(() => rawText(props.block.text))
const command = computed(() => rawText(props.block.command))
const commandMarkdown = computed(() => (command.value.trim() ? fencedCodeBlock(command.value, 'sh') : ''))
const cwd = computed(() => stringValue(props.block.cwd))
const stdout = computed(() => rawText(props.block.stdout))
const stderr = computed(() => rawText(props.block.stderr))
const logLabel = computed(() => {
  const stream = stringValue(props.block.stream)
  if (stream === 'stdout') return t('chat.toolDetails.stdout')
  if (stream === 'stderr') return t('chat.toolDetails.stderr')
  return stream
})
const exitCode = computed(() => (typeof props.block.exit_code === 'number' ? props.block.exit_code : null))

const pageSize = 20
const page = ref(0)
const copied = ref(false)
const listItems = computed(() => {
  if (kind.value === 'table') return jsonArray(props.block.rows).filter(Array.isArray)
  if (kind.value === 'search_results') return jsonArray(props.block.items)
  if (kind.value === 'file_changes') return jsonArray(props.block.changes)
  return []
})
const pageCount = computed(() => Math.ceil(listItems.value.length / pageSize))
const pageStart = computed(() => page.value * pageSize)
const listPage = computed(() => listItems.value.slice(pageStart.value, pageStart.value + pageSize))
watch([kind, () => props.block.id], () => (page.value = 0))
watch(pageCount, (count) => (page.value = Math.min(page.value, Math.max(0, count - 1))))
watch(
  () => props.block,
  () => (copied.value = false),
)

async function copyList() {
  const block = props.block
  const ok = await copyTextToClipboard(prettyJson(block))
  if (props.block === block) copied.value = ok
  if (!ok) toasts.push('error', t('common.copyFailed'))
}

const tableColumns = computed(() => jsonArray(props.block.columns).map(stringValue))

function formatCell(value: JsonValue | undefined): string {
  if (value === null || value === undefined) return ''
  return typeof value === 'object' ? JSON.stringify(value) : String(value)
}

const searchResults = computed(() =>
  listPage.value.map((raw, index) => {
    const item = jsonRecord(raw)
    const uri = stringValue(item.url)
    return {
      key: pageStart.value + index,
      title: stringValue(item.title) || uri || `Result ${pageStart.value + index + 1}`,
      uri,
      snippet: stringValue(item.snippet),
    }
  }),
)

const fileChanges = computed(() =>
  listPage.value.map((raw, index) => {
    const item = jsonRecord(raw)
    return {
      key: pageStart.value + index,
      path: stringValue(item.path) || `file-${pageStart.value + index + 1}`,
      status: stringValue(item.kind),
    }
  }),
)

const progressPercent = computed(() =>
  typeof props.block.total === 'number' && props.block.total > 0 && typeof props.block.completed === 'number'
    ? Math.max(0, Math.min(100, Math.floor((props.block.completed * 100) / props.block.total)))
    : null,
)
const progressCount = computed(() =>
  typeof props.block.completed === 'number'
    ? `${props.block.completed}${typeof props.block.total === 'number' ? `/${props.block.total}` : ''}${stringValue(props.block.unit) ? ` ${stringValue(props.block.unit)}` : ''}`
    : '',
)
</script>

<template>
  <div class="min-w-0 text-[13px] leading-snug">
    <AgenaContentOutput
      v-if="kind === 'content' && sessionId && contentResource.resource_id"
      :key="contentResource.resource_id"
      :resource="contentResource"
      :session-id="sessionId"
      :format="contentFormat"
    />
    <ProcessControls
      v-else-if="kind === 'shell_process' && sessionId && nativePart && processId"
      :session-id="sessionId"
      :id="processId"
    />
    <Button
      v-else-if="kind === 'agent_session' && agentSessionId"
      size="sm"
      variant="outline"
      class="max-w-full"
      :title="agentSessionLabel || t('chat.operations.openAgentSession')"
      @click="chat.selectSession(agentSessionId)"
    >
      <RiGitBranchLine class="h-4 w-4 shrink-0" />
      <span class="truncate">{{ agentSessionLabel || t('chat.operations.openAgentSession') }}</span>
    </Button>
    <div
      v-else-if="kind === 'agent_session' && agentSessionFallbackId"
      class="inline-flex max-w-full items-center gap-1.5 rounded-md border border-border/70 bg-muted/30 px-2.5 py-1 text-xs text-muted-foreground"
      :title="agentSessionFallbackId"
    >
      <RiGitBranchLine class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
      <span class="truncate font-medium text-foreground/85">
        {{ agentSessionLabel || t('chat.operations.agent') }}
      </span>
      <code class="max-w-[14rem] truncate rounded bg-background/70 px-1 py-0.5 font-mono text-[11px] text-muted-foreground">
        {{ agentSessionFallbackId }}
      </code>
    </div>
    <Button
      v-else-if="kind === 'browser_page' && sessionId && nativePart && browserPageId && openBrowser"
      size="sm"
      variant="outline"
      @click="openBrowser(sessionId, browserPageId)"
    >
      <RiGlobalLine class="h-4 w-4" />
      {{ browserCopy('open') }}
    </Button>
    <p v-else-if="unavailableResource" class="py-1 text-xs text-muted-foreground">
      {{ unavailableResource }} <span aria-hidden="true">·</span> {{ t('chat.partStatus.unavailable') }}
    </p>
    <MarkdownRenderer v-else-if="kind === 'markdown'" :content="bodyText" mode="markdown" :stream="stream" />

    <pre
      v-else-if="kind === 'text'"
      class="overflow-x-auto whitespace-pre-wrap break-words font-mono text-xs leading-snug text-foreground/90"
      >{{ bodyText }}</pre
    >
    <CodeBlock v-else-if="kind === 'log'" :code="bodyText" :label="logLabel || undefined" lang="text" compact />

    <div v-else-if="kind === 'command'" class="space-y-1">
      <div v-if="cwd" class="font-mono text-[10px] text-muted-foreground">{{ cwd }}</div>
      <MarkdownRenderer v-if="commandMarkdown" :content="commandMarkdown" mode="markdown" :stream="false" />
      <CodeBlock v-if="stdout" :code="stdout" :label="t('chat.toolDetails.stdout')" lang="text" compact />
      <CodeBlock v-if="stderr" :code="stderr" :label="t('chat.toolDetails.stderr')" lang="text" compact />
      <div v-if="exitCode !== null" class="font-mono text-[11px] text-muted-foreground">
        {{ t('chat.activityLog.exitCode', { code: exitCode }) }}
      </div>
    </div>

    <CodeBlock v-else-if="kind === 'json'" :code="prettyJson(block.value ?? null)" lang="json" compact />

    <AgenaDiffBlock v-else-if="kind === 'diff'" :diff="rawText(block.diff)" :parsed-files="diffFiles" />

    <div v-else-if="kind === 'table'" class="overflow-x-auto border-y border-border/60">
      <table class="w-full border-collapse text-left text-xs">
        <thead class="text-muted-foreground">
          <tr>
            <th
              v-for="(column, columnIndex) in tableColumns"
              :key="columnIndex"
              scope="col"
              class="border-b border-border/60 px-2 py-1 font-medium"
            >
              {{ column }}
            </th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="(row, rowIndex) in listPage"
            :key="pageStart + rowIndex"
            class="border-b border-border/35 last:border-b-0"
          >
            <td
              v-for="(_, columnIndex) in tableColumns"
              :key="columnIndex"
              class="min-w-24 max-w-xl break-words px-2 py-1 align-top whitespace-pre-wrap"
            >
              {{ formatCell(row[columnIndex]) }}
            </td>
          </tr>
        </tbody>
      </table>
    </div>

    <ol v-else-if="kind === 'search_results'" :start="pageStart + 1" class="interaction-width space-y-2" role="list">
      <li v-for="result in searchResults" :key="result.key" class="space-y-1">
        <AgenaResourceLink :href="result.uri" :label="result.title" :description="result.uri" :icon="RiGlobalLine" />
        <p v-if="result.snippet" class="px-1 text-xs leading-relaxed text-muted-foreground">{{ result.snippet }}</p>
      </li>
    </ol>

    <ul
      v-else-if="kind === 'file_changes'"
      class="divide-y divide-border/40 border-y border-border/60 font-mono text-xs"
      role="list"
    >
      <li v-for="change in fileChanges" :key="change.key" class="flex min-w-0 items-center gap-3 py-1">
        <span class="min-w-0 flex-1 truncate" :title="change.path">{{ change.path }}</span>
        <span v-if="change.status" class="text-muted-foreground">{{ change.status }}</span>
      </li>
    </ul>

    <div v-else-if="mediaAttachment" class="space-y-1">
      <AgenaAttachmentPreview
        :attachment="mediaAttachment"
        :session-id="sessionId"
        :workspace-root="workspaceRoot"
        @open="openMedia"
      />
      <p v-if="mediaOpenError" class="text-xs text-destructive" role="alert">{{ mediaOpenError }}</p>
    </div>

    <div v-else-if="kind === 'progress'" class="space-y-1.5 border-y border-border/50 py-1">
      <div class="flex items-center justify-between gap-3 text-xs">
        <span class="min-w-0 break-words">{{ stringValue(block.phase) }}</span>
        <span class="shrink-0 font-mono text-[10px] text-muted-foreground">{{ progressCount }}</span>
        <span v-if="progressPercent !== null" class="shrink-0 font-mono text-[10px] text-muted-foreground">
          {{ progressPercent }}%
        </span>
      </div>
      <div
        v-if="progressPercent !== null"
        class="h-1 overflow-hidden rounded-full bg-muted"
        role="progressbar"
        :aria-valuenow="progressPercent"
        :aria-valuemin="0"
        :aria-valuemax="100"
        :aria-label="stringValue(block.phase)"
      >
        <div class="h-full bg-primary" :style="{ width: `${progressPercent}%` }" />
      </div>
    </div>

    <CodeBlock
      v-else-if="kind === 'custom' && Object.keys(jsonRecord(block.presentation)).length"
      :code="prettyJson(block.presentation)"
      lang="json"
      compact
    />

    <CodeBlock
      v-else
      :code="prettyJson(kind === 'custom' ? (block.schema ?? block) : (block.value ?? block.presentation ?? block))"
      lang="json"
      compact
    />
    <div v-if="listItems.length" class="part-actionbar mt-1">
      <button type="button" tabindex="0" class="part-action" @click="copyList">
        <RiCheckLine v-if="copied" class="text-primary" aria-hidden="true" />
        <RiClipboardLine v-else aria-hidden="true" />
        {{ copied ? t('common.copied') : t('chat.toolDetails.copyAll') }}
      </button>
      <template v-if="pageCount > 1">
        <button type="button" tabindex="0" class="part-action" :disabled="page === 0" @click="page--">
          {{ t('common.previousPage') }}
        </button>
        <button type="button" tabindex="0" class="part-action" :disabled="page + 1 === pageCount" @click="page++">
          {{ t('chat.toolDetails.showMore') }}
        </button>
        <span class="text-xs text-muted-foreground" role="status">
          {{
            t('chat.toolDetails.listRange', {
              first: formatNumber(pageStart + 1),
              last: formatNumber(pageStart + listPage.length),
              total: formatNumber(listItems.length),
            })
          }}
        </span>
      </template>
    </div>
  </div>
</template>
