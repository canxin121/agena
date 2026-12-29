<script setup lang="ts">
import { RiEditLine, RiFolder6Line, RiSettings3Line } from '@remixicon/vue'
import { computed, defineAsyncComponent, onScopeDispose, provide, ref, unref, useId, watch } from 'vue'
import { useResizeObserver, useWindowSize } from '@vueuse/core'
import { useI18n } from 'vue-i18n'
import {
  RiArrowDownLine,
  RiArrowDownDoubleLine,
  RiArrowUpLine,
  RiAttachmentLine,
  RiLoader4Line,
  RiSendPlane2Line,
  RiStackLine,
  RiStopCircleLine,
  RiBrainAi3Line,
  RiSpeedUpLine,
  RiSearchLine,
  RiCloseLine,
  RiCommandLine,
  RiCornerDownRightLine,
  RiBookOpenLine,
  RiErrorWarningLine,
  RiGitBranchLine,
  RiSparklingLine,
} from '@remixicon/vue'

import BotWelcome from './BotWelcome.vue'
import BotAvatar from '@/features/bots/BotAvatar.vue'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import { compactPathLabel, useMobileHeaderSlot } from '@/layout/mobileHeaderHost'
import { readServerAuthTokenVersion, subscribeServerAuthTokenVersion } from '@/lib/serverAuthToken'
import { openBrowserKey } from '@/features/browser/api'
import VerticalSplitPane from '@/components/ui/VerticalSplitPane.vue'
import MessageList from '@/components/chat/MessageList.vue'
import QueuedMessages from '@/components/chat/QueuedMessages.vue'
import TranscriptKeyboardToolbar from '@/components/chat/TranscriptKeyboardToolbar.vue'
import { getComposerInput } from './composerInput'
import Composer from '@/components/chat/Composer.vue'
import RenameSessionDialog from '@/components/chat/RenameSessionDialog.vue'
import ChoiceDialog from '@/components/ui/ChoiceDialog.vue'
import AttachProjectDialog from '@/components/chat/AttachProjectDialog.vue'
import AttachmentsPanel from '@/components/chat/AttachmentsPanel.vue'
import CommandPalette from '@/components/chat/CommandPalette.vue'
import PromptHistoryPalette from '@/components/chat/PromptHistoryPalette.vue'
import UserMessageHistoryPopover from '@/components/chat/UserMessageHistoryPopover.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Button from '@/components/ui/Button.vue'
import OptionMenu from '@/components/ui/OptionMenu.vue'
import ToolbarChipButton from '@/components/ui/ToolbarChipButton.vue'
import ContextUsageChip from '@/components/chat/ContextUsageChip.vue'
import ExternalAgentComposerChips from '@/components/chat/ExternalAgentComposerChips.vue'
import AgentProfileChip from '@/components/settings/AgentProfileChip.vue'
import type { ChatPageViewContext } from './chatPageViewContext'
import { externalAgentSuggestionLabel } from './acpSessionControls'
import type { OptionMenuItem } from '@/components/ui/optionMenu.types'
import { resolveComposerToolbarLayout } from './composerToolbarLayout'
import { DEFAULT_MOBILE_COMPOSER_HEIGHT, MIN_DESKTOP_COMPOSER_HEIGHT } from './useChatComposerLayout'
import { useBtwStore } from '@/stores/btw'
import { skillCatalogKey } from './skillReferences'
import type { ComposerPickerKind } from './composerPickerTypes'
import { optionOpenEdge } from '@/lib/keyboardNavigation'
import { resolveOverlayAnchorElement, type OverlayAnchor } from '@/lib/overlayAnchor'

const SessionOperationFooter = defineAsyncComponent(() => import('@/components/chat/SessionOperationFooter.vue'))
const WorkspaceChangesSection = defineAsyncComponent(() => import('@/components/chat/WorkspaceChangesSection.vue'))
const WorkingDirectoriesSection = defineAsyncComponent(() => import('@/components/chat/WorkingDirectoriesSection.vue'))
const BtwSection = defineAsyncComponent(() => import('@/components/chat/BtwSection.vue'))
const PlanSection = defineAsyncComponent(() => import('@/components/chat/PlanSection.vue'))
const SessionBrowser = defineAsyncComponent(() => import('@/features/browser/SessionBrowser.vue'))
const btw = useBtwStore()

// This view is template-only: it takes a context bag from ChatPage.
// Keep it "dumb" so we can aggressively split ChatPage logic into composables.
const props = defineProps<{ ctx: ChatPageViewContext }>()
const ctx = props.ctx
const commandListId = `commands-${useId()}`
const pane = useWorkspacePaneContext()
const paneVisible = computed(() => pane?.isVisible.value ?? true)
const browserOpen = ref(false)
const browserMounted = ref(false)
const browserPageId = ref<string>()
const browserRequestId = computed(() => ctx.chat.getBrowserTakeoverRequestId(ctx.chat.selectedSessionId || ''))
const browserSessionId = ref('')
const authVersion = ref(readServerAuthTokenVersion())
onScopeDispose(
  subscribeServerAuthTokenVersion((version) => {
    authVersion.value = version
  }),
)
function openBrowser(sessionId: string, pageId?: string) {
  browserSessionId.value = sessionId
  browserPageId.value = pageId
  browserMounted.value = true
  browserOpen.value = true
}
provide(openBrowserKey, openBrowser)
watch([() => ctx.chat.selectedSessionId, authVersion], () => {
  browserOpen.value = false
  browserPageId.value = undefined
  browserSessionId.value = ''
})

watch(paneVisible, (visible) => {
  if (!visible) browserOpen.value = false
})

function showBrowser(pageId?: string) {
  if (ctx.chat.selectedSessionId) openBrowser(ctx.chat.selectedSessionId, pageId)
}

function copyKeyboardMessage(id: string) {
  const message = ctx.chat.messages.find((message) => String(message.info.id) === id)
  if (message) ctx.handleCopyMessage(message)
}

const { t } = useI18n()

const {
  // Template refs (these are refs created in ChatPage).
  pageRef,
  scrollEl,
  contentEl,
  bottomEl,
  composerBarRef,
  composerRef,
  composerControlsRef,
  composerPickerRef,
  transcriptSearchInputRef,
  externalAgentLabel,
  modelTriggerRef,
  profileTriggerRef,
  thinkingTriggerRef,
  speedTriggerRef,

  // Stores / state.
  chat,
  ui,
  attachedFiles,
  pendingAttachments,
  skillCatalog,
  skillCatalogLoading,
  loadSkillCatalog,
  attachSkill,
  failedAttachmentDraft,
  restoreFailedAttachmentDraft,
  discardFailedAttachmentDraft,
  attachmentsBusy,
  attachmentsPanelOpen,
  draft,

  // Message list.
  renderBlocks,
  pendingInitialScrollSessionId,
  loadingOlder,
  showTimestamps,
  formatTime,
  copiedMessageId,
  revertBusyMessageId,
  isBot,
  botName,
  botAvatar,
  openBotEditor,
  openBotProjects,
  fillBotSuggestion,
  sessionEnded,
  currentPhase,
  showRunLoading,

  // Activity.
  activityCollapseSignal,
  transcriptPartExpanded,
  setTranscriptPartExpanded,
  loadFoldedActivity,
  transcriptVimEnabled,
  transcriptVimModeLabel,
  transcriptVimCommandLabel,
  transcriptSearchOpen,
  transcriptSearchQuery,
  transcriptSearchSummary,
  selectTranscriptNode,
  isTranscriptNodeSelected,
  isTranscriptNodeSearchMatch,
  setTranscriptSearchQuery,
  handleTranscriptSearchKeydown,
  openTranscriptSearch,
  jumpTranscriptSearch,
  closeTranscriptSearch,

  // Scroll/nav.
  handleScroll,
  handleWheel,
  isAtBottom,
  navigableMessageIds,
  navIndex,
  navTotal,
  navTotalLabel,
  navCurrentOrdinal,
  navPrev,
  navNext,
  navToMessage,
  scrollToBottom,

  // Composer layout.
  composerFullscreenActive,
  composerMaxHeight,
  composerSplitTopCollapsed,
  composerTargetHeight,
  handleComposerResize,
  resetComposerHeight,
  toggleEditorFullscreen,
  formatBytes,
  handleDrop,
  handlePaste,
  handleDraftInput,
  handleDraftKeydown,
  handlePromptHistoryKeydown,
  closePromptHistory,
  closeCommandPalette,
  selectPromptHistoryEntry,
  updatePromptHistoryQuery,
  handleCommandPaletteKeydown,
  commandOpen,
  commandQuery,
  commandIndex,
  commandFocusSearch,
  commands,
  commandsLoading,
  commandIcon,
  openCommandPalette,
  selectCommand,
  setCommandQuery,
  promptHistoryOpen,
  promptHistoryQuery,
  promptHistoryEntries,
  promptHistoryIndex,
  promptHistoryAutoFocus,
  handleFileInputChange,
  removeAttachment,
  clearAttachments,
  openFilePicker,
  openProjectAttachDialog,
  toggleAttachmentsPanel,
  setAttachmentsPanelOpen,
  closeAttachmentsPanel,

  // Retry notice.

  // Model and run mode picker.
  composerPickerOpen,
  composerPickerTitle,
  composerPickerSearchable,
  composerPickerSearchPlaceholder,
  composerPickerQuery,
  setComposerPickerQuery,
  composerPickerHelperText,
  composerPickerEmptyText,
  composerPickerGroups,
  composerPickerLoading,
  composerPickerRefreshable,
  refreshComposerPickerOptions,
  setComposerPickerOpen,
  handleComposerPickerSelect,
  hasThinkingModesForSelection,
  hasSpeedModesForSelection,

  // Chip labels.
  modelHint,
  modelStatusLabel,
  toggleComposerPicker,
  thinkingModeHint,
  thinkingModeChipLabel,
  speedModeHint,
  speedModeChipLabel,
  composerBottomRightStatus,
  composerStatusExtra,

  // Usage + primary action.
  queuedMessages,
  queuePaused,
  queueBusy,
  queueStopChoiceOpen,
  queueAction,
  canSteerQueuedMessage,
  steerQueuedMessage,
  recallQueuedMessage,
  keepQueueStopped,
  sessionUsage,
  showComposerStopAction,
  composerStopDisabled,
  composerPrimaryDisabled,
  handleComposerPrimaryAction,
  handleComposerStopAction,
  aborting,
  sending,

  // Dialogs.
  renameDialogOpen,
  renameDraft,
  renameBusy,
  saveRename,
  clearDialogOpen,
  clearDialogOptions,
  handleClearDialogSelect,
  attachProjectDialogOpen,
  attachProjectPath,
  sessionDirectory,
  sessionTitle,
  addProjectAttachment,

  // Message actions.
  isStreamingAssistantMessage,
  handleForkFromMessage,
  handleRevertFromMessage,
  handleCopyMessage,
} = ctx

const attachmentsTriggerRef = ref<OverlayAnchor>(null)
const skillTriggerRef = ref<OverlayAnchor>(null)
const sendTriggerRef = ref<OverlayAnchor>(null)
const skillPickerOpen = ref(false)
const skillPickerQuery = ref('')
const sendActionMenuOpen = ref(false)
const pickerOpenAt = ref<'first' | 'last'>()
const { width: viewportWidth } = useWindowSize()
// The composer's context chip owns its popover, like the other session chips.
const contextUsageOpen = ref(false)
const COMPOSER_DESKTOP_MENU_GAP_PX = 16
const COMPOSER_DESKTOP_MENU_VIEWPORT_MARGIN_PX = 8

const composerToolbarLayout = computed(() => resolveComposerToolbarLayout(ui.isCompactTouch, viewportWidth.value))
const splitComposerChipRows = computed(() => composerToolbarLayout.value.splitChipRows)
const modelChipTextClass = computed(() =>
  splitComposerChipRows.value
    ? 'text-[11px] font-mono font-medium truncate max-w-[88px]'
    : 'text-[11px] sm:text-xs font-mono font-medium truncate max-w-[150px] sm:max-w-[220px]',
)
const modeChipTextClass = computed(() =>
  splitComposerChipRows.value
    ? 'text-[11px] font-mono font-medium truncate max-w-[64px]'
    : 'text-[11px] sm:text-xs font-mono font-medium truncate max-w-[96px] sm:max-w-[140px]',
)

const attachmentsCount = computed(() => {
  const list = unref(attachedFiles)
  return Array.isArray(list) ? list.length : 0
})

const attachmentsCountLabel = computed(() => {
  const n = attachmentsCount.value
  if (n > 99) return '99+'
  return String(n)
})

function handleAttachProjectFromPanel() {
  closeAttachmentsPanel()
  openProjectAttachDialog()
}

const splitMinHeight = computed(() =>
  ui.isCompactLayout ? DEFAULT_MOBILE_COMPOSER_HEIGHT : MIN_DESKTOP_COMPOSER_HEIGHT,
)
const splitMaxHeight = computed(() => {
  if (unref(composerFullscreenActive)) return undefined
  const max = unref(composerMaxHeight)
  return max === undefined ? undefined : Math.max(splitMinHeight.value, max)
})
const splitHeight = computed(() =>
  unref(composerFullscreenActive)
    ? unref(composerTargetHeight)
    : Math.min(unref(composerTargetHeight), splitMaxHeight.value ?? Infinity),
)

// Match the space a classic scrollbar reserves beside the transcript.
const scrollbarGutter = ref(0)
useResizeObserver(scrollEl, () => {
  const element = scrollEl.value
  scrollbarGutter.value = element ? Math.max(0, element.offsetWidth - element.clientWidth) : 0
})

const activePickerAnchor = computed(() => {
  const mode = unref(composerPickerOpen)
  if (mode === 'model') return resolveOverlayAnchorElement(unref(modelTriggerRef))
  if (mode === 'profile') return resolveOverlayAnchorElement(unref(profileTriggerRef))
  if (mode === 'thinking') return resolveOverlayAnchorElement(unref(thinkingTriggerRef))
  if (mode === 'speed') return resolveOverlayAnchorElement(unref(speedTriggerRef))
  return null
})

const activeAttachmentsAnchor = computed(() => resolveOverlayAnchorElement(unref(attachmentsTriggerRef)))
const activeSkillAnchor = computed(() => resolveOverlayAnchorElement(unref(skillTriggerRef)))
const activeSendActionAnchor = computed(() => resolveOverlayAnchorElement(unref(sendTriggerRef)))
const sendActionMenuGroups = computed(() => [
  {
    id: 'send-actions',
    items: [
      {
        id: 'queue',
        label: String(t('chat.page.primary.queueAction')),
        description: String(
          t(
            ui.hasHardwareKeyboard
              ? 'chat.page.primary.queueActionDescriptionShortcut'
              : 'chat.page.primary.queueActionDescription',
          ),
        ),
        icon: RiSendPlane2Line,
      },
      {
        id: 'steer',
        label: String(t('chat.page.primary.steerAction')),
        description: String(
          t(
            ui.hasHardwareKeyboard
              ? 'chat.page.primary.steerActionDescriptionShortcut'
              : 'chat.page.primary.steerActionDescription',
          ),
        ),
        icon: RiCornerDownRightLine,
      },
    ],
  },
])
const skillPickerGroups = computed(() => [
  {
    id: 'skills',
    title: String(t('chat.skills.title')),
    items: unref(skillCatalog).map((skill) => ({
      id: skillCatalogKey(skill),
      label: skill.title || skill.id,
      description: skill.docs?.summary || String(t('chat.skills.referenceDescription')),
      icon: RiBookOpenLine,
      keywords: [skill.plugin_id, ...(skill.aliases || [])].join(' '),
    })),
  },
])

function setSkillPickerOpen(open: boolean) {
  skillPickerOpen.value = open
  if (open) {
    setComposerPickerOpen(false)
    sendActionMenuOpen.value = false
    closeAttachmentsPanel()
    closePromptHistory()
    closeCommandPalette()
    void loadSkillCatalog()
  } else {
    skillPickerQuery.value = ''
  }
}

function setSendActionMenuOpen(open: boolean) {
  sendActionMenuOpen.value = open
  if (open) {
    setComposerPickerOpen(false)
    setSkillPickerOpen(false)
    closeAttachmentsPanel()
    closePromptHistory()
    closeCommandPalette()
  }
}

function handleSendButtonClick() {
  if (unref(composerPrimaryDisabled)) return
  if (unref(showComposerStopAction) && ctx.canSteerActiveRun.value) {
    setSendActionMenuOpen(!sendActionMenuOpen.value)
    return
  }
  sendActionMenuOpen.value = false
  handleComposerPrimaryAction()
}

function selectSendActionOption(item: OptionMenuItem) {
  sendActionMenuOpen.value = false
  if (item.id === 'steer') {
    void ctx.steerActiveRun()
    return
  }
  handleComposerPrimaryAction()
}

watch(
  [() => unref(showComposerStopAction), () => unref(composerPrimaryDisabled), () => ctx.canSteerActiveRun.value],
  ([showStop, disabled, canSteer]) => {
    if (!showStop || disabled || !canSteer) sendActionMenuOpen.value = false
  },
)

function toggleFooterPicker(kind: ComposerPickerKind | 'skills', event?: KeyboardEvent) {
  if (ctx.acpIsReadOnly.value) return
  const open = kind === 'skills' ? skillPickerOpen.value : unref(composerPickerOpen) === kind
  const edge = event && optionOpenEdge(event)
  if (event) {
    if (!edge || open) return
    event.preventDefault()
    event.stopPropagation()
  }
  pickerOpenAt.value = edge
  if (kind === 'skills') setSkillPickerOpen(!open)
  else {
    if (skillPickerOpen.value) setSkillPickerOpen(false)
    void toggleComposerPicker(kind)
  }
}

watch([() => unref(composerPickerOpen), skillPickerOpen], ([composerOpen, skillsOpen]) => {
  if (!composerOpen && !skillsOpen) pickerOpenAt.value = undefined
})

watch(
  () => unref(sessionDirectory),
  () => {
    if (skillPickerOpen.value) void loadSkillCatalog()
  },
)

function selectSkillOption(item: OptionMenuItem) {
  setSkillPickerOpen(false)
  void attachSkill(item.id)
}

// `ref="..."` in templates doesn't count as usage for TS.
void pageRef
void scrollEl
void contentEl
void bottomEl
void composerBarRef
void composerRef
void composerControlsRef
void composerPickerRef
void transcriptSearchInputRef
void modelTriggerRef
void profileTriggerRef
void thinkingTriggerRef
void speedTriggerRef
const openMobileSidebar = () => ui.setSessionSwitcherOpen(true)
const mobileHeader = useMobileHeaderSlot(() => ui.isCompactLayout && paneVisible.value && !ui.isSessionSwitcherOpen)
const mobileHeaderTitle = computed(() =>
  unref(isBot)
    ? String(unref(botName) || '')
    : String(unref(sessionTitle) || (chat.selectedSessionId ? `Session ${chat.selectedSessionId}` : t('nav.chat'))),
)
const mobileHeaderSubtitle = computed(() => {
  const parts: string[] = []
  const phase = String(unref(currentPhase) || '')
  if (phase && phase !== 'idle') parts.push(phase)
  if (!unref(isBot)) {
    const dirLabel = compactPathLabel(unref(sessionDirectory))
    if (dirLabel) parts.push(dirLabel)
  }
  return parts.join(' · ')
})
</script>

<template>
  <section ref="pageRef" class="h-full min-h-0 flex flex-col overflow-hidden relative">
    <Teleport v-if="mobileHeader.titleTarget.value" :to="mobileHeader.titleTarget.value">
      <div class="min-w-0">
        <div class="flex items-center gap-1.5 truncate text-[13px] font-semibold leading-tight">
          <BotAvatar v-if="isBot" :name="botName" :avatar="botAvatar" size="xs" data-testid="bot-header-avatar" />
          <span v-if="isBot" data-testid="bot-name" class="truncate">{{ botName }}</span>
          <span v-else class="truncate">{{ mobileHeaderTitle }}</span>
        </div>
        <div v-if="mobileHeaderSubtitle" class="truncate font-mono text-[10px] leading-3 text-muted-foreground">
          {{ mobileHeaderSubtitle }}
        </div>
      </div>
    </Teleport>

    <Teleport v-if="mobileHeader.actionsTarget.value && isBot" :to="mobileHeader.actionsTarget.value">
      <IconButton
        data-testid="bot-settings"
        size="sm"
        class="h-8 w-8 shrink-0"
        :tooltip="String(t('bot.settings'))"
        :aria-label="String(t('bot.settings'))"
        :is-touch-pointer="ui.isTouchPointer"
        @click="openBotEditor"
      >
        <RiEditLine class="h-4 w-4" />
      </IconButton>
    </Teleport>

    <VerticalSplitPane
      :model-value="splitHeight"
      :collapse-top="composerSplitTopCollapsed"
      @update:model-value="handleComposerResize"
      @dblclick="resetComposerHeight"
      :min-height="splitMinHeight"
      :max-height="splitMaxHeight"
      :disabled="ui.isCompactLayout"
    >
      <template #top>
        <div class="relative flex h-full min-h-0 flex-col" data-vim-chat-surface="true">
          <header
            v-if="!mobileHeader.active.value || transcriptSearchOpen"
            class="shrink-0 border-b border-border/70 bg-background/92 backdrop-blur"
          >
            <div v-if="!mobileHeader.active.value" class="chat-message-column flex min-h-10 items-center gap-3 py-1">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2 truncate text-sm font-semibold">
                  <BotAvatar
                    v-if="isBot"
                    :name="botName"
                    :avatar="botAvatar"
                    size="xs"
                    data-testid="bot-header-avatar"
                  />
                  <span v-if="isBot" data-testid="bot-name" class="truncate">{{ botName }}</span>
                  <span v-else class="truncate">{{
                    sessionTitle || (chat.selectedSessionId ? `Session ${chat.selectedSessionId}` : t('nav.chat'))
                  }}</span>
                </div>
                <div v-if="isBot" class="text-[11px] leading-4 text-muted-foreground">{{ t('bot.sidebarHint') }}</div>
                <div v-else-if="sessionDirectory" class="truncate font-mono text-[10px] text-muted-foreground">
                  {{ sessionDirectory }}
                </div>
              </div>
              <div class="flex shrink-0 items-center gap-2 font-mono text-[10px] text-muted-foreground">
                <span v-if="currentPhase !== 'idle'">{{ currentPhase }}</span>
                <template v-if="transcriptVimEnabled">
                  <span v-if="transcriptVimCommandLabel" class="text-foreground">{{ transcriptVimCommandLabel }}</span>
                  <span
                    class="font-semibold"
                    :class="{
                      'text-primary': transcriptVimModeLabel === 'INSERT',
                      'text-amber-600 dark:text-amber-400': transcriptVimModeLabel.startsWith('VISUAL'),
                      'text-emerald-700 dark:text-emerald-300': transcriptVimModeLabel === 'NAVIGATE',
                    }"
                    >{{ transcriptVimModeLabel }}</span
                  >
                </template>
                <template v-if="isBot">
                  <IconButton
                    data-testid="bot-settings"
                    class="h-6 w-6"
                    :tooltip="String(t('bot.settings'))"
                    :aria-label="String(t('bot.settings'))"
                    :is-touch-pointer="ui.isTouchPointer"
                    @click="openBotEditor"
                    ><RiSettings3Line class="h-3.5 w-3.5"
                  /></IconButton>
                  <IconButton
                    class="h-9 w-9"
                    :tooltip="String(t('bot.projects'))"
                    :aria-label="String(t('bot.projects'))"
                    :is-touch-pointer="ui.isTouchPointer"
                    @click="openBotProjects"
                    ><RiFolder6Line class="h-4 w-4"
                  /></IconButton>
                </template>
              </div>
            </div>

            <div
              v-if="transcriptSearchOpen"
              class="chat-message-column flex items-center gap-2 py-1.5"
              :class="{ 'border-t border-border/50': !mobileHeader.active.value }"
            >
              <RiSearchLine class="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
              <span v-if="transcriptVimEnabled" class="font-mono text-xs text-primary">{{
                transcriptVimCommandLabel.startsWith('?') ? '?' : '/'
              }}</span>
              <input
                ref="transcriptSearchInputRef"
                :value="transcriptSearchQuery"
                type="text"
                class="h-7 min-w-0 flex-1 border-0 bg-transparent px-0 font-mono text-xs outline-none"
                autocomplete="off"
                spellcheck="false"
                :aria-label="t('chat.page.transcriptSearch.open')"
                @input="setTranscriptSearchQuery(($event.target as HTMLInputElement).value)"
                @keydown="handleTranscriptSearchKeydown"
              />
              <span class="font-mono text-[10px] text-muted-foreground">{{ transcriptSearchSummary }}</span>
              <IconButton
                class="h-6 w-6"
                :tooltip="t('chat.page.transcriptSearch.previous')"
                :is-touch-pointer="ui.isTouchPointer"
                :aria-label="t('chat.page.transcriptSearch.previous')"
                @click="jumpTranscriptSearch(true)"
              >
                <RiArrowUpLine class="h-3.5 w-3.5" />
              </IconButton>
              <IconButton
                class="h-6 w-6"
                :tooltip="t('chat.page.transcriptSearch.next')"
                :is-touch-pointer="ui.isTouchPointer"
                :aria-label="t('chat.page.transcriptSearch.next')"
                @click="jumpTranscriptSearch(false)"
              >
                <RiArrowDownLine class="h-3.5 w-3.5" />
              </IconButton>
              <button
                type="button"
                class="inline-flex h-6 w-6 items-center justify-center text-muted-foreground hover:text-foreground"
                :aria-label="t('common.close')"
                @click="closeTranscriptSearch(false)"
              >
                <RiCloseLine class="h-3.5 w-3.5" />
              </button>
            </div>
          </header>

          <TranscriptKeyboardToolbar
            v-if="chat.selectedSessionId && !transcriptVimEnabled && (!isBot || chat.messages.length)"
            :root="pageRef"
            :has-older="!chat.selectedHistory.exhausted"
            :load-older="ctx.loadOlderHistory"
            :copy-message="copyKeyboardMessage"
            :search="() => openTranscriptSearch(true)"
            :input="() => getComposerInput(composerRef)?.focus()"
          />

          <div class="relative min-h-0 flex-1">
            <div
              ref="scrollEl"
              class="h-full min-h-0 chat-scroll overflow-y-auto [overflow-anchor:none]"
              data-scrollbar="chat"
              @scroll="handleScroll"
              @wheel="handleWheel"
            >
              <div ref="contentEl" class="min-w-0 py-1">
                <div class="chat-message-column">
                  <BotWelcome
                    :name="botName"
                    :avatar="botAvatar"
                    v-if="
                      isBot &&
                      !chat.messages.length &&
                      !chat.messagesLoading &&
                      !chat.selectedAttention &&
                      !showRunLoading
                    "
                    @suggestion="fillBotSuggestion"
                  />
                  <div v-if="chat.messages.length" class="min-h-6 px-2 pb-1" data-transcript-chrome="true">
                    <button
                      v-if="!chat.selectedHistory.exhausted || loadingOlder"
                      type="button"
                      class="flex min-h-7 items-center gap-2 rounded-md px-2 text-xs text-muted-foreground hover:bg-accent hover:text-foreground disabled:cursor-wait"
                      :disabled="loadingOlder"
                      @click="ctx.loadOlderHistory"
                    >
                      <RiLoader4Line v-if="loadingOlder" class="h-3.5 w-3.5 animate-spin" />
                      <RiArrowUpLine v-else class="h-3.5 w-3.5" />
                      {{ t(loadingOlder ? 'chat.messages.loadingOlder' : 'chat.messages.loadOlder') }}
                    </button>
                    <span v-else class="px-2 text-[11px] text-muted-foreground">{{
                      t('chat.messages.historyStart')
                    }}</span>
                    <p
                      v-if="chat.historyErrorBySession[chat.selectedSessionId || '']"
                      role="alert"
                      class="px-2 text-xs text-destructive"
                    >
                      {{ chat.historyErrorBySession[chat.selectedSessionId || ''] }}
                    </p>
                  </div>
                  <MessageList
                    :is-compact-layout="ui.isCompactLayout"
                    :is-compact-touch="ui.isCompactTouch"
                    :selected-session-id="chat.selectedSessionId"
                    :messages-loading="chat.messagesLoading"
                    :messages-error="chat.messagesError"
                    :render-blocks="renderBlocks"
                    :pending-initial-scroll-session-id="pendingInitialScrollSessionId"
                    :loading-older="loadingOlder"
                    :activity-page-size="chat.transcriptPartPageSize"
                    :fold-loading-by-key="chat.foldLoadingByKey"
                    :fold-error-by-key="chat.foldErrorByKey"
                    :show-timestamps="showTimestamps"
                    :format-time="formatTime"
                    :copied-message-id="copiedMessageId"
                    :revert-busy-message-id="revertBusyMessageId"
                    :is-streaming-assistant-message="isStreamingAssistantMessage"
                    :show-run-loading="showRunLoading"
                    :session-ended="sessionEnded"
                    :current-phase="currentPhase"
                    :activity-collapse-signal="activityCollapseSignal"
                    :is-part-expanded="transcriptPartExpanded"
                    :is-node-selected="isTranscriptNodeSelected"
                    :is-node-search-match="isTranscriptNodeSearchMatch"
                    :pending-attention="chat.selectedAttention"
                    :open-mobile-sidebar="openMobileSidebar"
                    :can-fork-message="ctx.canForkMessage"
                    :can-revert-message="ctx.canRevertMessage"
                    :revert-in-place-only="ctx.revertInPlaceOnly.value"
                    @fork="handleForkFromMessage"
                    @revert="handleRevertFromMessage"
                    @copy="handleCopyMessage"
                    @part-toggle="setTranscriptPartExpanded"
                    @fold-expand="loadFoldedActivity"
                    @reveal-parts="ctx.preparePartReveal"
                    @node-select="selectTranscriptNode"
                    @set-activity-page-size="ctx.setTranscriptPartPageSize"
                  />
                </div>
                <div ref="bottomEl" class="h-px w-full" aria-hidden="true" />
              </div>
            </div>

            <!-- Floating message navigation (user messages only) -->
            <div
              v-if="
                !composerFullscreenActive &&
                !(ui.isCompactLayout && ui.isSessionSwitcherOpen) &&
                (navigableMessageIds.length > 0 || (!isAtBottom && chat.messages.length))
              "
              class="pointer-events-none absolute right-3 z-20 flex flex-col items-center gap-2"
              :style="{ bottom: '12px' }"
            >
              <IconButton
                v-if="
                  navigableMessageIds.length > 1 || (navigableMessageIds.length > 0 && !chat.selectedHistory.exhausted)
                "
                variant="outline"
                class="pointer-events-auto h-8 w-8 rounded-full bg-background/80 backdrop-blur"
                :tooltip="t('chat.page.nav.previousUserMessage')"
                :is-touch-pointer="ui.isTouchPointer"
                :aria-label="t('chat.page.nav.previousUserMessage')"
                @click="navPrev"
                :disabled="(navIndex <= 0 && chat.selectedHistory.exhausted) || loadingOlder"
              >
                <RiArrowUpLine class="h-4 w-4" />
              </IconButton>
              <IconButton
                v-if="navigableMessageIds.length > 1"
                variant="outline"
                class="pointer-events-auto h-8 w-8 rounded-full bg-background/80 backdrop-blur"
                :tooltip="t('chat.page.nav.nextUserMessage')"
                :is-touch-pointer="ui.isTouchPointer"
                :aria-label="t('chat.page.nav.nextUserMessage')"
                @click="navNext"
                :disabled="navIndex >= navigableMessageIds.length - 1"
              >
                <RiArrowDownLine class="h-4 w-4" />
              </IconButton>

              <UserMessageHistoryPopover
                v-if="navigableMessageIds.length > 0"
                :session-id="chat.selectedSessionId"
                :messages="chat.messages"
                :history-exhausted="chat.selectedHistory.exhausted"
                :server-user-message-count="chat.selectedHistory.userMessageCount"
                :current-ordinal="unref(navCurrentOrdinal)"
                :total-count="unref(navTotal)"
                :total-label="unref(navTotalLabel)"
                :show-timestamps="unref(showTimestamps)"
                :format-time="formatTime"
                :is-touch-pointer="ui.isTouchPointer"
                :is-compact-layout="ui.isCompactLayout"
                :loading-jump="unref(loadingOlder)"
                @select="navToMessage"
              />

              <!-- Keep this slot fixed so other controls don't move -->
              <IconButton
                variant="outline"
                class="h-8 w-8 rounded-full bg-background/80 backdrop-blur"
                :tooltip="t('chat.page.nav.bottom')"
                :is-touch-pointer="ui.isTouchPointer"
                :aria-label="t('chat.page.nav.bottom')"
                :class="!isAtBottom && chat.messages.length ? 'pointer-events-auto' : 'invisible pointer-events-none'"
                @click="scrollToBottom('smooth')"
              >
                <RiArrowDownDoubleLine class="h-4 w-4" />
              </IconButton>
            </div>
          </div>
          <div class="shrink-0" :style="{ paddingInlineEnd: `${scrollbarGutter}px` }">
            <div class="chat-column">
              <div
                v-if="ctx.acpIsReadOnly.value && (externalAgentLabel || ctx.acpReadOnlyReason.value !== 'history')"
                role="status"
                class="mb-1.5 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-xs text-amber-900 dark:text-amber-200"
              >
                <span class="flex min-w-0 items-center gap-1.5">
                  <RiErrorWarningLine class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                  <span class="break-words">
                    {{
                      ctx.acpReadOnlyReason.value === 'mirrored_subagent'
                        ? t('chat.nativeAgent.readOnlySubagent')
                        : t('chat.nativeAgent.readOnlyHistory')
                    }}
                  </span>
                </span>
                <div class="flex shrink-0 items-center gap-1.5">
                  <Button
                    v-if="ctx.acpParentSessionId.value"
                    type="button"
                    size="sm"
                    variant="outline"
                    class="h-7 shrink-0 border-amber-500/40 bg-background/80 px-2.5 text-xs text-foreground hover:bg-background"
                    @click="chat.selectSession(ctx.acpParentSessionId.value)"
                  >
                    <RiGitBranchLine class="mr-1 h-3.5 w-3.5" />
                    {{ t('chat.nativeAgent.returnToParent') }}
                  </Button>
                  <Button
                    v-if="ctx.acpCanForkSession.value"
                    type="button"
                    size="sm"
                    variant="outline"
                    class="h-7 shrink-0 border-amber-500/40 bg-background/80 px-2.5 text-xs text-foreground hover:bg-background"
                    :disabled="ctx.acpForkBusy.value"
                    @click="ctx.forkAcpSession()"
                  >
                    <RiLoader4Line v-if="ctx.acpForkBusy.value" class="mr-1 h-3.5 w-3.5 animate-spin" />
                    <RiGitBranchLine v-else class="mr-1 h-3.5 w-3.5" />
                    {{ t('chat.nativeAgent.forkToContinue') }}
                  </Button>
                </div>
              </div>
              <div
                v-if="
                  externalAgentLabel &&
                  ctx.canFillExternalAgentSuggestion.value &&
                  ctx.externalAgentSuggestions.value.length > 0
                "
                class="mb-1.5 flex flex-wrap items-center gap-1.5"
                :aria-label="t('chat.externalAgentDetails.suggestions')"
              >
                <RiSparklingLine class="h-3.5 w-3.5 shrink-0 text-primary/80" aria-hidden="true" />
                <button
                  v-for="(suggestion, index) in ctx.externalAgentSuggestions.value.slice(0, 4)"
                  :key="index"
                  type="button"
                  class="max-w-full truncate rounded-full border border-border/75 bg-muted/25 px-2.5 py-1 text-xs text-foreground/90 transition-colors hover:border-primary/40 hover:bg-primary/10 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  :title="externalAgentSuggestionLabel(suggestion)"
                  @click="ctx.fillExternalAgentSuggestion(suggestion)"
                >
                  {{ externalAgentSuggestionLabel(suggestion) }}
                </button>
              </div>
            </div>
          </div>
        </div>
      </template>

      <template #bottom>
        <div
          ref="composerBarRef"
          class="h-full flex flex-col min-h-0 bg-background/85 backdrop-blur ios-keyboard-safe-area"
          :style="{ paddingInlineEnd: `${scrollbarGutter}px` }"
          :data-keyboard-avoid="composerFullscreenActive ? 'resize' : 'shift'"
        >
          <div
            class="chat-column flex flex-1 flex-col min-h-0"
            :class="ui.isCompactLayout ? 'pt-2 pb-2' : 'pt-2.5 pb-4'"
          >
            <div class="relative flex flex-1 flex-col min-h-0">
              <div v-if="failedAttachmentDraft" role="status" class="mb-2 rounded border border-border p-2 text-sm">
                <p>{{ t('chat.attachments.failedDraftSaved') }}</p>
                <p class="text-xs text-muted-foreground">
                  {{ t('chat.attachments.recoverySession', { session: failedAttachmentDraft.sessionId }) }}
                </p>
                <button
                  type="button"
                  class="mr-3 underline"
                  :disabled="sending || attachmentsBusy"
                  @click="restoreFailedAttachmentDraft"
                >
                  {{ t('chat.attachments.restoreFailedDraft') }}
                </button>
                <button type="button" class="underline" :disabled="sending" @click="discardFailedAttachmentDraft">
                  {{ t('chat.attachments.discardFailedDraft') }}
                </button>
              </div>
              <Composer
                ref="composerRef"
                v-model:draft="draft"
                :fullscreen="composerFullscreenActive"
                :disabled="ctx.acpIsReadOnly.value"
                :placeholder="
                  ctx.acpIsReadOnly.value
                    ? ctx.acpReadOnlyReason.value === 'mirrored_subagent'
                      ? String(t('chat.nativeAgent.readOnlySubagentPlaceholder'))
                      : String(t('chat.nativeAgent.readOnlyHistory'))
                    : undefined
                "
                :attached-files="attachedFiles"
                :pending-attachments="pendingAttachments"
                :command-open="commandOpen"
                :command-list-id="commandListId"
                :command-active-id="commands[commandIndex] ? `${commandListId}-${commandIndex}` : undefined"
                class="flex-1 shrink-0 sm:shrink min-h-0"
                @toggleFullscreen="toggleEditorFullscreen"
                @drop="handleDrop"
                @paste="handlePaste"
                @draftInput="handleDraftInput"
                @draftKeydown="handleDraftKeydown"
                @filesSelected="handleFileInputChange"
                @removeAttachment="removeAttachment"
              >
                <template #status>
                  <span class="flex w-max items-center gap-1 whitespace-nowrap">
                    <template v-if="ctx.agentParentId.value">
                      <button
                        type="button"
                        class="pointer-events-auto flex min-h-7 items-center gap-1 rounded px-1 text-primary hover:bg-secondary/50 focus-visible:ring-1 focus-visible:ring-ring"
                        @click.stop="ctx.navigateToSession(ctx.agentParentId.value)"
                      >
                        <RiGitBranchLine class="h-3 w-3" />
                        <span :class="modeChipTextClass">{{ t('chat.operations.parentSession') }}</span>
                      </button>
                      <span class="text-muted-foreground/50">|</span>
                    </template>
                    <template v-else-if="ctx.sideParentId.value">
                      <button
                        type="button"
                        data-oc-keyboard-tap="blur"
                        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-primary hover:bg-secondary/50 hover:text-foreground"
                        :title="t('chat.btw.returnToParent')"
                        :aria-label="t('chat.btw.returnToParent')"
                        @mousedown.prevent
                        @click.stop="ctx.returnFromSide"
                      >
                        <RiGitBranchLine class="h-3 w-3" />
                        <span :class="modeChipTextClass">{{ t('chat.btw.sideChip') }}</span>
                      </button>
                      <span class="text-muted-foreground/50">|</span>
                    </template>
                    <ExternalAgentComposerChips
                      v-if="externalAgentLabel && chat.selectedSessionId"
                      :key="`${authVersion}:${chat.selectedSessionId}`"
                      :session-id="chat.selectedSessionId"
                      :label="externalAgentLabel"
                      :agent="chat.selectedSession?.external_agent"
                      :live-options="chat.selectedSessionExecution?.external_agent_options"
                      :execution-ready="Boolean(chat.selectedSessionExecution)"
                      :disabled="ctx.acpIsReadOnly.value"
                      :model-chip-text-class="modelChipTextClass"
                      :mode-chip-text-class="modeChipTextClass"
                      :guard-option-change="ctx.guardAcpOptionChange"
                    />
                    <button
                      v-else
                      ref="modelTriggerRef"
                      type="button"
                      data-oc-keyboard-tap="blur"
                      class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground hover:bg-secondary/50 hover:text-foreground"
                      :class="composerPickerOpen === 'model' ? 'bg-secondary/60 text-foreground' : ''"
                      :title="modelHint"
                      :aria-label="t('chat.composer.picker.modelTitle')"
                      aria-haspopup="dialog"
                      :aria-expanded="composerPickerOpen === 'model'"
                      @mousedown.prevent
                      @click.stop="toggleFooterPicker('model')"
                      @keydown="toggleFooterPicker('model', $event)"
                    >
                      <RiStackLine class="h-3 w-3" />
                      <span :class="modelChipTextClass">{{ modelStatusLabel }}</span>
                    </button>
                    <span
                      v-if="(!externalAgentLabel || ctx.acpSupportsSystemPrompt.value) && chat.selectedSessionId"
                      ref="profileTriggerRef"
                      class="inline-flex"
                    >
                      <AgentProfileChip
                        :profile="chat.selectedSessionExecution?.profile"
                        :profile-is-default="chat.selectedSessionExecution?.profile_is_default"
                        :open="composerPickerOpen === 'profile'"
                        @select="toggleFooterPicker('profile')"
                        @keydown="toggleFooterPicker('profile', $event)"
                      />
                    </span>
                    <template v-if="!externalAgentLabel && hasThinkingModesForSelection">
                      <span class="text-muted-foreground/50">|</span>
                      <button
                        ref="thinkingTriggerRef"
                        type="button"
                        data-oc-keyboard-tap="blur"
                        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground hover:bg-secondary/50 hover:text-foreground"
                        :class="composerPickerOpen === 'thinking' ? 'bg-secondary/60 text-foreground' : ''"
                        :title="thinkingModeHint"
                        :aria-label="t('chat.composer.picker.thinkingTitle')"
                        aria-haspopup="dialog"
                        :aria-expanded="composerPickerOpen === 'thinking'"
                        @mousedown.prevent
                        @click.stop="toggleFooterPicker('thinking')"
                        @keydown="toggleFooterPicker('thinking', $event)"
                      >
                        <RiBrainAi3Line class="h-3 w-3" />
                        <span :class="modeChipTextClass">{{ thinkingModeChipLabel }}</span>
                      </button>
                    </template>
                    <template v-if="!externalAgentLabel && hasSpeedModesForSelection">
                      <span class="text-muted-foreground/50">|</span>
                      <button
                        ref="speedTriggerRef"
                        type="button"
                        data-oc-keyboard-tap="blur"
                        class="pointer-events-auto flex min-h-7 touch-manipulation items-center gap-1 rounded px-1 py-0.5 text-muted-foreground hover:bg-secondary/50 hover:text-foreground"
                        :class="composerPickerOpen === 'speed' ? 'bg-secondary/60 text-foreground' : ''"
                        :title="speedModeHint"
                        :aria-label="t('chat.composer.picker.speedTitle')"
                        aria-haspopup="dialog"
                        :aria-expanded="composerPickerOpen === 'speed'"
                        @mousedown.prevent
                        @click.stop="toggleFooterPicker('speed')"
                        @keydown="toggleFooterPicker('speed', $event)"
                      >
                        <RiSpeedUpLine class="h-3 w-3" />
                        <span :class="modeChipTextClass">{{ speedModeChipLabel || t('common.default') }}</span>
                      </button>
                    </template>
                    <template v-if="sessionUsage">
                      <span class="text-muted-foreground/50">|</span>
                      <ContextUsageChip
                        :session-id="chat.selectedSessionId || ''"
                        :usage="sessionUsage"
                        :open="contextUsageOpen"
                        :busy="currentPhase === 'busy'"
                        :can-compact="ctx.canCompactSession.value"
                        :compacting="ctx.compactingSession.value"
                        @update:open="contextUsageOpen = $event"
                        @compact="ctx.handleCompactCurrentSession"
                      />
                    </template>
                    <template v-if="composerStatusExtra">
                      <span class="text-muted-foreground/50">|</span>
                      <span class="text-muted-foreground">{{ composerStatusExtra }}</span>
                    </template>
                  </span>
                </template>
                <template #bottomLeft>
                  <QueuedMessages
                    v-if="queuedMessages.length > 0"
                    :messages="queuedMessages"
                    :session-id="chat.selectedSessionId"
                    :paused="queuePaused"
                    :busy="queueBusy"
                    :stop-choice-open="queueStopChoiceOpen"
                    :can-steer-first="canSteerQueuedMessage"
                    @steer="steerQueuedMessage($event)"
                    @recall="recallQueuedMessage($event)"
                    @remove="queueAction('remove', $event)"
                    @clear="queueAction('clear')"
                    @pause="queueAction('pause')"
                    @resume="queueAction('resume')"
                    @keep-stopped="keepQueueStopped"
                  />
                  <PlanSection
                    v-if="ctx.planVisible.value"
                    :state="ctx.planViewer"
                    :label="composerBottomRightStatus"
                    :open="ctx.planViewerOpen.value"
                    @update:open="ctx.planViewerOpen.value = $event"
                  />
                  <SessionOperationFooter
                    v-if="chat.selectedSessionId && paneVisible"
                    :key="`${chat.selectedSessionId}:${authVersion}`"
                    v-model:schedules-open="ctx.schedulesOpen.value"
                    v-model:team-open="ctx.teamOpen.value"
                    :session-id="chat.selectedSessionId"
                    :messages="chat.messages"
                    :busy="currentPhase !== 'idle'"
                    :child-count="chat.selectedSession?.child_session_count"
                    :browser-open="browserOpen"
                    :browser-requested="Boolean(browserRequestId)"
                    @browser="showBrowser"
                  />
                  <WorkspaceChangesSection
                    v-if="chat.selectedSessionId"
                    :key="chat.selectedSessionId + ':files'"
                    :session-id="chat.selectedSessionId"
                    :directory="sessionDirectory || ''"
                    :busy="currentPhase !== 'idle'"
                  />
                  <WorkingDirectoriesSection
                    v-if="chat.selectedSessionId && sessionDirectory && !isBot"
                    :key="chat.selectedSessionId + ':dirs'"
                    v-model:open="ctx.workingDirectoriesOpen.value"
                    :session-id="chat.selectedSessionId"
                    :directory="sessionDirectory"
                    :revision="ctx.workingDirectoriesRevision.value"
                    :disabled="ctx.acpIsReadOnly.value"
                    :read-only="ctx.acpIsReadOnly.value"
                  />
                  <BtwSection
                    v-if="chat.selectedSessionId && btw.sessions.has(chat.selectedSessionId)"
                    :key="chat.selectedSessionId + ':btw'"
                    :session-id="chat.selectedSessionId"
                    :portal-target="pageRef"
                  />
                </template>
                <template #overlay>
                  <PromptHistoryPalette
                    :open="promptHistoryOpen"
                    :auto-focus="promptHistoryAutoFocus"
                    :query="promptHistoryQuery"
                    :entries="promptHistoryEntries"
                    :active-index="promptHistoryIndex"
                    @update:query="updatePromptHistoryQuery"
                    @update:active-index="(value) => (promptHistoryIndex = value)"
                    @keydown="handlePromptHistoryKeydown"
                    @select="selectPromptHistoryEntry"
                    @dismiss="closePromptHistory"
                  />
                  <CommandPalette
                    :list-id="commandListId"
                    :open="commandOpen"
                    :auto-focus="commandFocusSearch"
                    :loading="commandsLoading"
                    :query="commandQuery"
                    :commands="commands"
                    :active-index="commandIndex"
                    :command-icon="commandIcon"
                    @update:query="setCommandQuery"
                    @update:active-index="(value) => (commandIndex = value)"
                    @keydown="handleCommandPaletteKeydown"
                    @select="selectCommand"
                    @dismiss="closeCommandPalette"
                  />
                </template>
                <template #controls>
                  <div ref="composerControlsRef" class="relative">
                    <OptionMenu
                      :open="skillPickerOpen"
                      :open-at="pickerOpenAt"
                      :query="skillPickerQuery"
                      :groups="skillPickerGroups"
                      :title="t('chat.skills.title')"
                      :mobile-title="t('chat.skills.title')"
                      :search-placeholder="t('chat.skills.search')"
                      :empty-text="t('chat.skills.empty')"
                      :loading="unref(skillCatalogLoading)"
                      :is-compact-touch="ui.isCompactTouch"
                      :desktop-fixed="true"
                      :desktop-anchor-el="activeSkillAnchor"
                      :desktop-gap-px="COMPOSER_DESKTOP_MENU_GAP_PX"
                      :desktop-viewport-margin-px="COMPOSER_DESKTOP_MENU_VIEWPORT_MARGIN_PX"
                      desktop-placement="top-start"
                      desktop-class="w-[min(420px,calc(100vw-1rem))]"
                      @update:open="setSkillPickerOpen"
                      @update:query="(value) => (skillPickerQuery = value)"
                      @select="selectSkillOption"
                    />
                    <OptionMenu
                      ref="composerPickerRef"
                      :open="Boolean(composerPickerOpen)"
                      :open-at="pickerOpenAt"
                      :close-on-select="composerPickerOpen !== 'profile'"
                      :query="composerPickerQuery"
                      :groups="composerPickerGroups"
                      :title="composerPickerTitle"
                      :mobile-title="composerPickerTitle"
                      :searchable="composerPickerSearchable"
                      :search-placeholder="composerPickerSearchPlaceholder"
                      :empty-text="composerPickerEmptyText"
                      :helper-text="composerPickerHelperText"
                      :loading="composerPickerLoading"
                      :refreshable="composerPickerRefreshable"
                      :on-refresh="refreshComposerPickerOptions"
                      :is-compact-touch="ui.isCompactTouch"
                      :desktop-fixed="true"
                      :desktop-anchor-el="activePickerAnchor"
                      :desktop-gap-px="COMPOSER_DESKTOP_MENU_GAP_PX"
                      :desktop-viewport-margin-px="COMPOSER_DESKTOP_MENU_VIEWPORT_MARGIN_PX"
                      :paginated="composerPickerOpen === 'model'"
                      :page-size="80"
                      pagination-mode="group"
                      :collapsible-groups="composerPickerOpen === 'model'"
                      desktop-placement="top-start"
                      desktop-class="w-[min(420px,calc(100vw-1rem))]"
                      filter-mode="external"
                      @update:open="setComposerPickerOpen"
                      @update:query="setComposerPickerQuery"
                      @select="handleComposerPickerSelect"
                    />

                    <OptionMenu
                      :open="sendActionMenuOpen"
                      :groups="sendActionMenuGroups"
                      :title="t('chat.page.primary.sendMenuTitle')"
                      :mobile-title="t('chat.page.primary.sendMenuTitle')"
                      :searchable="false"
                      :is-compact-touch="ui.isCompactTouch"
                      :desktop-fixed="true"
                      :desktop-anchor-el="activeSendActionAnchor"
                      :desktop-gap-px="COMPOSER_DESKTOP_MENU_GAP_PX"
                      :desktop-viewport-margin-px="COMPOSER_DESKTOP_MENU_VIEWPORT_MARGIN_PX"
                      desktop-placement="top-end"
                      desktop-class="w-72 max-w-[calc(100vw-1rem)]"
                      @update:open="setSendActionMenuOpen"
                      @select="selectSendActionOption"
                    />

                    <div
                      class="composer-controls-surface flex w-full flex-row items-center justify-between gap-2 rounded-b-xl border-t border-border/60 bg-background/60 p-2 sm:px-2.5"
                    >
                      <!-- Region 1: attachments and actions. -->
                      <div
                        class="flex-1 flex flex-nowrap items-center gap-1 sm:gap-1.5 min-w-0 overflow-x-auto oc-scrollbar-hidden [&>*]:shrink-0"
                        data-oc-keyboard-tap="blur"
                      >
                        <IconButton
                          class="text-muted-foreground hover:text-foreground hover:bg-secondary/40"
                          :class="[commandOpen ? 'bg-secondary/60 text-foreground' : '']"
                          :disabled="ctx.acpIsReadOnly.value"
                          :tooltip="t('chat.commandPalette.title')"
                          :is-touch-pointer="ui.isTouchPointer"
                          :title="t('chat.commandPalette.title')"
                          :aria-label="t('chat.commandPalette.title')"
                          @mousedown.prevent
                          @click.stop="openCommandPalette()"
                        >
                          <RiCommandLine class="h-4 w-4" />
                        </IconButton>

                        <IconButton
                          ref="skillTriggerRef"
                          class="text-muted-foreground hover:text-foreground hover:bg-secondary/40"
                          :class="skillPickerOpen ? 'bg-secondary/60 text-foreground' : ''"
                          :disabled="ctx.acpIsReadOnly.value"
                          :tooltip="t('chat.skills.attach')"
                          :is-touch-pointer="ui.isTouchPointer"
                          :title="t('chat.skills.attach')"
                          :aria-label="t('chat.skills.attach')"
                          aria-haspopup="dialog"
                          :aria-expanded="skillPickerOpen"
                          @mousedown.prevent
                          @click.stop="toggleFooterPicker('skills')"
                          @keydown="toggleFooterPicker('skills', $event)"
                        >
                          <RiBookOpenLine class="h-4 w-4" />
                        </IconButton>

                        <ToolbarChipButton
                          ref="attachmentsTriggerRef"
                          :active="attachmentsPanelOpen"
                          :disabled="ctx.acpIsReadOnly.value"
                          :tooltip="
                            attachmentsCount > 0
                              ? t('chat.page.attachmentsWithCount', { count: attachmentsCount })
                              : t('chat.page.attachments')
                          "
                          :is-touch-pointer="ui.isTouchPointer"
                          :title="t('chat.page.attachments')"
                          :aria-label="t('chat.page.attachments')"
                          aria-haspopup="dialog"
                          :aria-expanded="attachmentsPanelOpen"
                          @mousedown.prevent
                          @click.stop="toggleAttachmentsPanel"
                        >
                          <RiAttachmentLine class="h-3.5 w-3.5 sm:h-4 sm:w-4 text-muted-foreground" />
                          <span
                            v-if="attachmentsBusy"
                            class="inline-flex items-center justify-center h-5 w-5 rounded-full border border-border/60 bg-background/60"
                            aria-hidden="true"
                          >
                            <RiLoader4Line class="h-3.5 w-3.5 animate-spin text-muted-foreground" />
                          </span>
                          <span
                            v-else-if="attachmentsCount > 0"
                            class="inline-flex items-center justify-center h-5 min-w-5 px-1 rounded-full border border-border/60 bg-secondary/60 text-[10px] font-mono tabular-nums"
                            aria-hidden="true"
                          >
                            {{ attachmentsCountLabel }}
                          </span>
                        </ToolbarChipButton>
                      </div>

                      <!-- Region 3: Stop & Send Actions -->
                      <div class="flex-none flex items-center gap-1.5">
                        <IconButton
                          v-if="showComposerStopAction"
                          variant="outline"
                          class="h-8 w-8 text-destructive hover:text-destructive"
                          data-oc-keyboard-tap="blur"
                          :tooltip="t('chat.page.primary.stopRunTooltip')"
                          :is-touch-pointer="ui.isTouchPointer"
                          :aria-label="t('chat.page.primary.stopRun')"
                          :aria-keyshortcuts="ui.hasHardwareKeyboard ? 'Control+.' : undefined"
                          :disabled="composerStopDisabled"
                          @click="handleComposerStopAction"
                        >
                          <RiLoader4Line v-if="aborting" class="h-4 w-4 animate-spin" />
                          <RiStopCircleLine v-else class="h-4 w-4" />
                        </IconButton>

                        <IconButton
                          ref="sendTriggerRef"
                          variant="outline"
                          class="h-8 w-8"
                          :class="sendActionMenuOpen ? 'bg-secondary/60 text-foreground' : ''"
                          data-oc-keyboard-tap="blur"
                          :tooltip="
                            showComposerStopAction && ctx.canSteerActiveRun.value
                              ? t('chat.page.primary.sendMenuTooltip')
                              : t('chat.page.primary.send')
                          "
                          :is-touch-pointer="ui.isTouchPointer"
                          :aria-label="
                            showComposerStopAction && ctx.canSteerActiveRun.value
                              ? t('chat.page.primary.sendMenuTitle')
                              : t('chat.page.primary.sendMessage')
                          "
                          :aria-haspopup="showComposerStopAction && ctx.canSteerActiveRun.value ? 'menu' : undefined"
                          :aria-expanded="
                            showComposerStopAction && ctx.canSteerActiveRun.value ? sendActionMenuOpen : undefined
                          "
                          :disabled="composerPrimaryDisabled"
                          @mousedown.prevent
                          @click.stop="handleSendButtonClick"
                        >
                          <RiLoader4Line v-if="sending" class="h-4 w-4 animate-spin" />
                          <RiSendPlane2Line v-else class="h-4 w-4" />
                        </IconButton>
                      </div>
                    </div>
                  </div>
                </template>
              </Composer>
            </div>
          </div>
        </div>
      </template>
    </VerticalSplitPane>
  </section>

  <!-- Mobile tools and picker menus are handled by OptionMenu. -->

  <RenameSessionDialog
    :open="renameDialogOpen"
    v-model:draft="renameDraft"
    :busy="renameBusy"
    @update:open="(v) => (renameDialogOpen = v)"
    @save="saveRename"
  />

  <ChoiceDialog
    :open="clearDialogOpen"
    :title="String(t('chat.clearDialog.title'))"
    :description="String(t('chat.clearDialog.description'))"
    :options="clearDialogOptions"
    :cancel-text="String(t('common.cancel'))"
    @update:open="(v) => (clearDialogOpen = v)"
    @select="handleClearDialogSelect"
  />

  <AttachProjectDialog
    :open="attachProjectDialogOpen"
    v-model:path="attachProjectPath"
    :base-path="sessionDirectory"
    :attached-count="attachedFiles.length"
    @update:open="(v) => (attachProjectDialogOpen = v)"
    @add="addProjectAttachment"
  />

  <SessionBrowser
    v-if="browserMounted && chat.selectedSessionId"
    v-model:open="browserOpen"
    :session-id="browserSessionId || chat.selectedSessionId"
    :request-id="chat.getBrowserTakeoverRequestId(browserSessionId || chat.selectedSessionId)"
    :initial-page-id="browserPageId"
  />
  <AttachmentsPanel
    :open="attachmentsPanelOpen"
    :is-compact-touch="ui.isCompactTouch"
    :desktop-anchor-el="activeAttachmentsAnchor"
    desktop-placement="top-start"
    :desktop-gap-px="COMPOSER_DESKTOP_MENU_GAP_PX"
    :desktop-viewport-margin-px="COMPOSER_DESKTOP_MENU_VIEWPORT_MARGIN_PX"
    :attached-files="attachedFiles"
    :allow-project="!isBot && (!chat.selectedSessionId || chat.selectedSession?.workspace_id != null)"
    :provider-label="String(unref(modelStatusLabel) || t('chat.selectedModelFallback'))"
    @delivery="
      (id, delivery) => {
        attachedFiles = attachedFiles.map((file) => (file.id === id ? { ...file, delivery } : file))
      }
    "
    :busy="attachmentsBusy"
    :format-bytes="formatBytes"
    @update:open="setAttachmentsPanelOpen"
    @remove="removeAttachment"
    @clear="clearAttachments"
    @attachLocal="openFilePicker"
    @attachProject="handleAttachProjectFromPanel"
  />
</template>

<style scoped>
.chat-scroll {
  /* Prevent browser scroll anchoring from fighting programmatic bottom pinning. */
  overflow-anchor: none;
  /* Avoid width reflow when the vertical scrollbar appears. */
  scrollbar-gutter: stable;
  /* Contain vertical overscroll so scrolling to the top does not trigger mobile pull-to-refresh. */
  overscroll-behavior-y: contain;
}

/* List motion (subtle reveal). */
.chatlist-enter-active,
.chatlist-leave-active {
  transition:
    opacity 160ms ease,
    transform 180ms ease;
}

.chatlist-enter-from,
.chatlist-leave-to {
  opacity: 0;
  transform: translateY(8px);
}
</style>
