<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  RiArchiveLine,
  RiArrowDownSLine,
  RiArrowRightSLine,
  RiCheckLine,
  RiCloseCircleLine,
  RiDeleteBinLine,
  RiInboxArchiveLine,
  RiInboxUnarchiveLine,
  RiLoader4Line,
} from '@remixicon/vue'

import ConfirmPopover from '@/components/ui/ConfirmPopover.vue'
import IconButton from '@/components/ui/IconButton.vue'
import InlineNameEditor from '@/components/ui/InlineNameEditor.vue'
import ListItemOverflowActionButton from '@/components/ui/ListItemOverflowActionButton.vue'
import SidebarListItem from '@/components/ui/SidebarListItem.vue'
import { formatTime } from '@/features/sessions/model/labels'
import {
  writeWorkspaceWindowTemplateToDataTransfer,
  type WorkspaceWindowTemplateDragData,
} from '@/layout/workspaceWindowDrag'
import {
  acpChildStatusBadge,
  acpSessionStatusDot,
  isAcpRowBusyState,
  type AcpConversationRow,
} from './acpSidebarModel'

const { t } = useI18n()

const props = withDefaults(
  defineProps<{
    row: AcpConversationRow
    selected: boolean
    uiIsCompactLayout: boolean
    openSessionId?: string
    opening?: boolean
    busy?: boolean
    canRename?: boolean
    canDelete?: boolean
    renaming?: boolean
    renameDraft?: string
    renameBusy?: boolean
  }>(),
  {
    openSessionId: '',
    opening: false,
    busy: false,
    canRename: false,
    canDelete: false,
    renaming: false,
    renameDraft: '',
    renameBusy: false,
  },
)

const emit = defineEmits<{
  (e: 'open'): void
  (e: 'toggle-expand'): void
  (e: 'open-menu', event: MouseEvent | PointerEvent): void
  (e: 'toggle-archive'): void
  (e: 'delete'): void
  (e: 'request-rename'): void
  (e: 'update:renameDraft', value: string): void
  (e: 'rename-save'): void
  (e: 'rename-cancel'): void
}>()

const statusMeta = computed(() => acpSessionStatusDot(props.row.state))
const childBadgeMeta = computed(() => acpChildStatusBadge(props.row.badgeKind))
const isChildRow = computed(() => props.row.kind === 'child')
const isInlineRename = computed(() => !isChildRow.value && props.renaming && !props.uiIsCompactLayout)
const isBusyState = computed(() => isAcpRowBusyState(props.row.state))
const indentPx = computed(() => 12 + Math.min(Math.max(0, props.row.depth), 4) * 14)

const canQuickArchive = computed(() => {
  if (isChildRow.value) return false
  if (!props.row.nativeId || !props.row.capabilities?.archive) return false
  if (props.row.capabilities.index && isBusyState.value) return false
  return true
})

const canQuickDelete = computed(() => !isChildRow.value && props.canDelete && !isBusyState.value)

const canDragToWorkspace = computed(() => {
  if (props.uiIsCompactLayout || isInlineRename.value || props.busy || props.opening) return false
  if (props.row.kind === 'draft' || props.row.kind === 'child') {
    return Boolean(String(props.row.sessionId || '').trim())
  }
  return Boolean(String(props.openSessionId || '').trim() || String(props.row.nativeId || '').trim())
})

function handleContextMenu(event: MouseEvent) {
  if (isInlineRename.value || isChildRow.value) return
  event.preventDefault()
  event.stopPropagation()
  emit('open-menu', event)
}

function handleRowClick() {
  if (isInlineRename.value) return
  emit('open')
}

function handleKeyboardRename(event: Event) {
  if (isChildRow.value || !props.canRename || props.renaming || props.busy) return
  event.preventDefault()
  emit('request-rename')
}

function handleRowDragStart(event: DragEvent) {
  if (!canDragToWorkspace.value) {
    event.preventDefault()
    return
  }

  const transfer = event.dataTransfer
  if (!transfer) {
    event.preventDefault()
    return
  }

  const title = String(props.row.title || '').trim() || undefined
  const isDirectSession = props.row.kind === 'draft' || props.row.kind === 'child'
  const directSid = isDirectSession
    ? String(props.row.sessionId || '').trim()
    : String(props.openSessionId || '').trim()

  let payload: WorkspaceWindowTemplateDragData | null = null
  if (directSid) {
    payload = {
      tab: 'acp',
      query: { sessionId: directSid },
      title,
      matchKeys: ['sessionId'],
    }
  } else if (props.row.nativeId && Number.isInteger(props.row.workspaceId) && props.row.workspaceId > 0) {
    payload = {
      tab: 'acp',
      title,
      matchKeys: ['sessionId'],
      acpOpen: {
        workspaceId: props.row.workspaceId,
        agent: props.row.agent,
        nativeId: props.row.nativeId,
      },
    }
  }

  if (!payload) {
    event.preventDefault()
    return
  }

  transfer.effectAllowed = 'copyMove'
  const ok = writeWorkspaceWindowTemplateToDataTransfer(transfer, payload)
  if (!ok) {
    event.preventDefault()
  }
}
</script>

<template>
  <SidebarListItem
    :data-keyboard-item="`acp-session:${row.key}`"
    :data-keyboard-label="row.title"
    :data-keyboard-level="2 + row.depth"
    :data-keyboard-expanded="row.hasChildren ? String(row.isExpanded) : undefined"
    :data-keyboard-selected="String(selected)"
    :active="selected"
    :indent="indentPx"
    :as="isInlineRename ? 'div' : 'button'"
    :actions-always-visible="isInlineRename || uiIsCompactLayout"
    :disabled="busy"
    :draggable="canDragToWorkspace"
    class="gap-2 relative"
    @click="handleRowClick"
    @dragstart="handleRowDragStart"
    @keyboard-rename="handleKeyboardRename"
    @contextmenu="handleContextMenu"
  >
    <template #icon>
      <div class="flex items-center gap-1 min-w-0">
        <button
          v-if="row.hasChildren"
          type="button"
          data-keyboard-toggle
          class="h-4 w-4 flex-shrink-0 inline-flex items-center justify-center rounded text-muted-foreground hover:text-foreground hover:dark:bg-accent/40 hover:bg-primary/6 cursor-pointer active:scale-95 transition"
          :aria-label="
            String(
              t(
                row.isExpanded
                  ? 'chat.sidebar.sessionRow.threadToggle.collapse'
                  : 'chat.sidebar.sessionRow.threadToggle.expand',
              ),
            )
          "
          :aria-expanded="row.isExpanded"
          @click.stop="emit('toggle-expand')"
        >
          <RiArrowDownSLine v-if="row.isExpanded" class="h-3.5 w-3.5" />
          <RiArrowRightSLine v-else class="h-3.5 w-3.5" />
        </button>
        <RiLoader4Line v-if="opening" class="h-3.5 w-3.5 flex-shrink-0 animate-spin text-primary" aria-hidden="true" />
        <template v-else-if="isChildRow">
          <RiLoader4Line
            v-if="row.badgeKind === 'running'"
            class="h-3.5 w-3.5 flex-shrink-0 animate-spin text-primary"
            :title="String(t(childBadgeMeta.labelKey))"
            :aria-label="String(t(childBadgeMeta.labelKey))"
          />
          <RiCloseCircleLine
            v-else-if="row.badgeKind === 'failed'"
            class="h-3.5 w-3.5 flex-shrink-0 text-destructive"
            :title="String(t(childBadgeMeta.labelKey))"
            :aria-label="String(t(childBadgeMeta.labelKey))"
          />
          <RiCloseCircleLine
            v-else-if="row.badgeKind === 'cancelled'"
            class="h-3.5 w-3.5 flex-shrink-0 text-muted-foreground/75"
            :title="String(t(childBadgeMeta.labelKey))"
            :aria-label="String(t(childBadgeMeta.labelKey))"
          />
          <span
            v-else-if="row.badgeKind === 'attention' && statusMeta.dotClass"
            class="inline-flex h-1.5 w-1.5 rounded-full flex-shrink-0"
            :class="statusMeta.dotClass"
            :title="String(t(statusMeta.labelKey))"
            :aria-label="String(t(statusMeta.labelKey))"
          />
          <RiCheckLine
            v-else
            class="h-3.5 w-3.5 flex-shrink-0 text-emerald-500"
            :title="String(t(childBadgeMeta.labelKey))"
            :aria-label="String(t(childBadgeMeta.labelKey))"
          />
        </template>
        <span
          v-else-if="statusMeta.dotClass"
          class="inline-flex h-1.5 w-1.5 rounded-full flex-shrink-0"
          :class="statusMeta.dotClass"
          :title="String(t(statusMeta.labelKey))"
          :aria-label="String(t(statusMeta.labelKey))"
        />
      </div>
    </template>

    <div class="flex w-full items-center min-w-0 gap-2">
      <template v-if="!isInlineRename">
        <div class="flex min-w-0 flex-1 items-center gap-1.5">
          <RiArchiveLine
            v-if="row.archived"
            class="h-3 w-3 flex-shrink-0 text-muted-foreground/70"
            :title="String(t('chat.nativeAgent.archived'))"
          />
          <span
            class="min-w-0 flex-1 truncate text-left"
            :class="isChildRow ? 'text-xs text-foreground/85' : 'typography-ui-label'"
            :title="row.title"
          >
            {{ row.title }}
          </span>
        </div>

        <span
          v-if="row.hasChildren && row.childCount > 0"
          class="rounded-full bg-muted/60 px-1.5 py-0.5 font-mono text-[10px] leading-none text-muted-foreground flex-shrink-0"
          :title="String(t('chat.nativeAgent.childSessionsCount', { count: row.childCount }))"
        >
          {{ row.childCount }}
        </span>

        <span v-if="row.updatedAtMs > 0" class="ml-auto font-mono text-[10px] text-muted-foreground/60 flex-shrink-0">
          {{ formatTime(row.updatedAtMs) }}
        </span>
      </template>

      <InlineNameEditor
        v-else
        :model-value="renameDraft"
        :label="t('chat.sidebar.sessionActions.rename.label')"
        :placeholder="t('chat.sidebar.sessionRow.placeholders.sessionTitle')"
        :busy="renameBusy"
        :busy-label="t('chat.sidebar.sessionRow.rename.saving')"
        :submit-label="t('chat.sidebar.sessionRow.rename.save')"
        :cancel-label="t('chat.sidebar.sessionRow.rename.cancel')"
        @update:model-value="emit('update:renameDraft', $event)"
        @submit="emit('rename-save')"
        @cancel="emit('rename-cancel')"
      />
    </div>

    <template #actions>
      <template v-if="!isInlineRename && !isChildRow">
        <ListItemOverflowActionButton
          data-keyboard-menu
          :mobile="uiIsCompactLayout"
          :label="String(t('chat.sidebar.sessionActions.menuTitle'))"
          @trigger="emit('open-menu', $event)"
        />

        <IconButton
          v-if="!uiIsCompactLayout && canQuickArchive"
          size="xs"
          class="text-muted-foreground hover:text-foreground hover:dark:bg-accent/40 hover:bg-primary/6"
          :title="String(t(row.archived ? 'chat.nativeAgent.unarchive' : 'chat.nativeAgent.archive'))"
          :aria-label="String(t(row.archived ? 'chat.nativeAgent.unarchive' : 'chat.nativeAgent.archive'))"
          :disabled="busy"
          @click.stop="emit('toggle-archive')"
        >
          <RiInboxUnarchiveLine v-if="row.archived" class="h-4 w-4" />
          <RiInboxArchiveLine v-else class="h-4 w-4" />
        </IconButton>

        <ConfirmPopover
          v-if="!uiIsCompactLayout && canQuickDelete"
          :title="
            String(
              t(row.kind === 'draft' ? 'chat.sidebar.sessionActions.delete.confirmTitle' : 'chat.nativeAgent.delete'),
            )
          "
          :description="
            String(
              t(
                row.kind === 'draft'
                  ? 'chat.sidebar.sessionActions.delete.confirmDescription'
                  : 'chat.nativeAgent.deleteDescription',
              ),
            )
          "
          :confirm-text="String(t('common.delete'))"
          :cancel-text="String(t('common.cancel'))"
          variant="destructive"
          @confirm="emit('delete')"
        >
          <IconButton
            size="xs"
            class="text-muted-foreground hover:text-destructive hover:dark:bg-accent/40 hover:bg-primary/6"
            :title="String(t('chat.sidebar.sessionActions.delete.label'))"
            :aria-label="String(t('chat.sidebar.sessionActions.delete.label'))"
            :disabled="busy"
            @click.stop
          >
            <RiDeleteBinLine class="h-4 w-4" />
          </IconButton>
        </ConfirmPopover>
      </template>
    </template>
  </SidebarListItem>
</template>
