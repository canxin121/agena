import type { ComputedRef, Ref, Component } from 'vue'

import type { RenderBlock, TranscriptDisplayPart } from '@/components/chat/messageList.types'
import type { OptionMenuGroup, OptionMenuItem } from '@/components/ui/optionMenu.types'
import type { AttachedFile, PendingAttachment } from '@/pages/chat/useChatAttachments'
import type { ComposerAttachment } from '@/pages/chat/attachmentIngestion'
import type { AttentionEvent, ExternalAgentSuggestion, MessageEntry, MessageFold } from '@/types/chat'
import type { Command } from './useChatCommands'
import type { SkillCatalogEntry } from './skillReferences'
import type { ComposerExpose } from './composerInput'
import type { JsonObject } from '@/types/json'
import type { RequestPerformance } from '@/types/usage'
import type { usePlanViewer } from './usePlanViewer'
import type { QueuedMessagePreview } from './queuedMessages'
import type { ComposerPickerKind } from './composerPickerTypes'
import type { ComposerCompactionChipState } from '@/lib/cacheBustGuard'

type DynamicRecord = JsonObject

type MaybeRef<T> = T | Ref<T> | ComputedRef<T>

type MessageRecordLike = {
  info?: {
    id?: string
    role?: string
    finish?: string
    time?: { created?: number }
    modelID?: string
  }
  parts?: DynamicRecord[]
}

type ContainsTargetExpose = { containsTarget?: (target: Node | null) => boolean }

type AttentionLike = AttentionEvent | null

type SessionUsageLike = {
  tokensLabel: string
  percentUsed: number | null
  capacityLabel?: string
  costLabel?: string
  tokensValue?: number | null
  lastCacheReadTokens?: number | null
  lastCacheInputTokens?: number | null
  lastCacheHitRate?: number | null
  previousCacheReadTokens?: number | null
  cacheReuseDropTokens?: number | null
  lastPerformance?: RequestPerformance | null
}

export type ChatPageViewContext = {
  isBot: ComputedRef<boolean>
  botName: Ref<string>
  botAvatar: Ref<string | null>
  openBotEditor: () => void
  openBotProjects: () => void
  fillBotSuggestion: (text: string) => void
  canFillExternalAgentSuggestion: ComputedRef<boolean>
  fillExternalAgentSuggestion: (suggestion: ExternalAgentSuggestion) => void
  externalAgentSuggestions: ComputedRef<ExternalAgentSuggestion[]>
  acpIsReadOnly: ComputedRef<boolean>
  acpReadOnlyReason: ComputedRef<'mirrored_subagent' | 'explicit' | 'history' | null>
  acpParentSessionId: ComputedRef<string | null>
  acpCanForkSession: ComputedRef<boolean>
  acpForkBusy: Ref<boolean>
  forkAcpSession: () => Promise<void>
  acpSupportsDirectories: ComputedRef<boolean>
  acpAdditionalDirectories: ComputedRef<string[]>
  acpDirectoriesSaving: Ref<boolean>
  updateAcpDirectories: (directories: string[]) => Promise<string[]>
  refreshAcpStatus: () => Promise<unknown>
  acpSupportsSystemPrompt: ComputedRef<boolean>
  guardAcpOptionChange: (change: {
    kind: string
    label: string
    fromLabel: string
    toLabel: string
    apply: () => Promise<void>
  }) => Promise<void>
  canCompactSession: ComputedRef<boolean>
  compactingSession: ComputedRef<boolean>
  handleCompactCurrentSession: () => Promise<void>
  composerCompactionChip: ComputedRef<ComposerCompactionChipState>
  compactBeforeNextSend: Ref<boolean>
  toggleCompactBeforeNextSend: () => void
  composerCompactionChipLabel: ComputedRef<string>
  composerCompactionChipTooltip: ComputedRef<string>
  canForkMessage: (messageId: string) => boolean
  canRevertMessage: (messageId: string) => boolean
  revertInPlaceOnly: ComputedRef<boolean>
  pageRef: Ref<HTMLElement | null>
  scrollEl: Ref<HTMLElement | null>
  contentEl: Ref<HTMLElement | null>
  bottomEl: Ref<HTMLElement | null>
  composerBarRef: Ref<HTMLElement | null>
  composerRef: Ref<ComposerExpose | null>
  composerControlsRef: Ref<HTMLElement | null>
  composerPickerRef: Ref<ContainsTargetExpose | null>
  externalAgentLabel: ComputedRef<string | undefined>
  modelTriggerRef: Ref<HTMLElement | null>
  profileTriggerRef: Ref<HTMLElement | null>
  thinkingTriggerRef: Ref<HTMLElement | null>
  speedTriggerRef: Ref<HTMLElement | null>
  transcriptSearchInputRef: Ref<HTMLInputElement | null>

  chat: {
    selectedSessionId: string | null
    selectedAttention: AttentionLike
    selectedHistory: { exhausted: boolean; limit: number; loading: boolean; userMessageCount?: number | null }
    transcriptPartPageSize: number
    messages: MessageEntry[]
    messagesLoading: boolean
    messagesError: string | null
  }
  ui: {
    isCompactLayout: boolean
    isCompactTouch: boolean
    isTouchPointer: boolean
    isMobileDevice: boolean
    isSessionSwitcherOpen: boolean
    setSessionSwitcherOpen: (open: boolean) => void
  }
  failedAttachmentDraft: MaybeRef<{ sessionId: string; text: string; files: ComposerAttachment[] } | null>
  restoreFailedAttachmentDraft: () => void
  discardFailedAttachmentDraft: () => void
  attachedFiles: Ref<AttachedFile[]>
  pendingAttachments: Ref<PendingAttachment[]>
  skillCatalog: MaybeRef<SkillCatalogEntry[]>
  skillCatalogLoading: MaybeRef<boolean>
  loadSkillCatalog: () => Promise<void>
  attachSkill: (key: string) => Promise<void>
  attachmentsBusy: MaybeRef<boolean>
  attachmentsPanelOpen: MaybeRef<boolean>
  draft: MaybeRef<string>

  renderBlocks: MaybeRef<RenderBlock[]>
  pendingInitialScrollSessionId: MaybeRef<string | null>
  loadingOlder: MaybeRef<boolean>
  showTimestamps: MaybeRef<boolean>
  formatTime: (ms?: number) => string
  copiedMessageId: MaybeRef<string>
  revertBusyMessageId: MaybeRef<string>
  sessionEnded: MaybeRef<boolean>
  currentPhase: MaybeRef<string>
  showRunLoading: MaybeRef<boolean>

  activityInitiallyExpandedForPart: (part: TranscriptDisplayPart) => boolean
  activityCollapseSignal: MaybeRef<number>
  setTranscriptPartPageSize: (size: number) => void
  isActivityExpanded: (key: string) => boolean
  setActivityExpanded: (key: string, expanded: boolean) => void
  isReasoningPart: (part: DynamicRecord) => boolean
  isMetaPart: (part: DynamicRecord) => boolean
  transcriptPartExpanded: (part: TranscriptDisplayPart) => boolean
  setTranscriptPartExpanded: (part: TranscriptDisplayPart, expanded: boolean) => void
  loadFoldedActivity: (fold: MessageFold, all: boolean) => void
  transcriptVimEnabled: MaybeRef<boolean>
  transcriptVimModeLabel: MaybeRef<string>
  transcriptVimCommandLabel: MaybeRef<string>
  transcriptSearchOpen: MaybeRef<boolean>
  transcriptSearchQuery: MaybeRef<string>
  transcriptSearchSummary: MaybeRef<string>
  openTranscriptSearch: (forward: boolean) => void
  jumpTranscriptSearch: (reverse: boolean) => void
  selectTranscriptNode: (key: string) => void
  isTranscriptNodeSelected: (key: string) => boolean
  isTranscriptNodeSearchMatch: (key: string) => boolean
  setTranscriptSearchQuery: (query: string) => void
  handleTranscriptSearchKeydown: (event: KeyboardEvent) => void
  closeTranscriptSearch: (clear?: boolean) => void

  handleScroll: (event?: Event) => void
  handleWheel: (event: WheelEvent) => void
  loadOlderHistory: () => Promise<boolean>
  preparePartReveal: () => void
  isAtBottom: MaybeRef<boolean>
  navigableMessageIds: MaybeRef<string[]>
  navBottomOffset: MaybeRef<string>
  navIndex: MaybeRef<number>
  navTotalLabel: MaybeRef<string>
  navCurrentOrdinal: MaybeRef<number>
  navPrev: () => void
  navNext: () => void
  scrollToBottom: (behavior?: ScrollBehavior) => void

  composerFullscreenActive: MaybeRef<boolean>
  // When true, the top pane is force-collapsed so the fullscreen composer stays pinned to the top.
  // This prevents transient mobile viewport metric changes (IME/toolbars) from briefly revealing
  // the message list and making the composer "jump".
  composerSplitTopCollapsed: MaybeRef<boolean>
  composerTargetHeight: MaybeRef<number>
  composerMaxHeight: MaybeRef<number | undefined>
  handleComposerResize: (height: number) => void
  resetComposerHeight: () => void
  toggleEditorFullscreen: () => void
  formatBytes: (bytes: number) => string
  handleDrop: (event: DragEvent) => void | Promise<void>
  handlePaste: (event: ClipboardEvent) => void | Promise<void>
  handleDraftInput: () => void
  handleDraftKeydown: (event: KeyboardEvent) => void
  handleCommandPaletteKeydown: (event: KeyboardEvent) => void
  handlePromptHistoryKeydown: (event: KeyboardEvent) => void
  closePromptHistory: () => void
  closeCommandPalette: () => void
  selectPromptHistoryEntry: (text?: string) => void
  updatePromptHistoryQuery: (query: string) => void
  commandOpen: MaybeRef<boolean>
  commandQuery: MaybeRef<string>
  commandIndex: MaybeRef<number>
  commandFocusSearch: MaybeRef<boolean>
  commands: MaybeRef<Command[]>
  commandsLoading: MaybeRef<boolean>
  commandIcon: (command: Command) => Component
  openCommandPalette: (query?: string, options?: { focusSearch?: boolean }) => void
  selectCommand: (command: Command) => void | Promise<void>
  setCommandQuery: (query: string) => void
  promptHistoryOpen: MaybeRef<boolean>
  promptHistoryQuery: MaybeRef<string>
  promptHistoryEntries: MaybeRef<string[]>
  promptHistoryIndex: MaybeRef<number>
  promptHistoryAutoFocus: MaybeRef<boolean>
  handleFileInputChange: (event: Event | FileList) => void | Promise<void>
  removeAttachment: (id: string) => void
  clearAttachments: () => void
  openFilePicker: () => void
  openProjectAttachDialog: () => void
  toggleAttachmentsPanel: () => void
  setAttachmentsPanelOpen: (open: boolean) => void | Promise<void>
  closeAttachmentsPanel: () => void

  canAbort: MaybeRef<boolean>
  abortRun: () => void | Promise<void>

  composerPickerOpen: MaybeRef<null | ComposerPickerKind>
  composerPickerTitle: MaybeRef<string>
  composerPickerSearchable: MaybeRef<boolean>
  composerPickerSearchPlaceholder: MaybeRef<string>
  composerPickerQuery: MaybeRef<string>
  setComposerPickerQuery: (query: string) => void
  composerPickerHelperText: MaybeRef<string>
  composerPickerEmptyText: MaybeRef<string>
  composerPickerGroups: MaybeRef<OptionMenuGroup[]>
  composerPickerLoading: MaybeRef<boolean>
  composerPickerRefreshable: MaybeRef<boolean>
  refreshComposerPickerOptions: () => void
  setComposerPickerOpen: (open: boolean) => void
  handleComposerPickerSelect: (item: OptionMenuItem) => void
  hasThinkingModesForSelection: MaybeRef<boolean>
  hasSpeedModesForSelection: MaybeRef<boolean>

  modelHint: MaybeRef<string>
  modelChipLabelMobile: MaybeRef<string>
  modelChipLabel: MaybeRef<string>
  modelStatusLabel: MaybeRef<string>
  toggleComposerPicker: (kind: ComposerPickerKind) => void | Promise<void>
  thinkingModeHint: MaybeRef<string>
  thinkingModeChipLabel: MaybeRef<string>
  speedModeHint: MaybeRef<string>
  speedModeChipLabel: MaybeRef<string>
  composerBottomRightStatus: MaybeRef<string>
  schedulesOpen: Ref<boolean>
  teamOpen: Ref<boolean>
  workingDirectoriesOpen: Ref<boolean>
  workingDirectoriesRevision: Ref<number>
  agentParentId: ComputedRef<string | null>
  returnFromSide: () => void
  sideParentId: ComputedRef<string | null>
  planViewer: ReturnType<typeof usePlanViewer>
  planViewerOpen: Ref<boolean>
  planVisible: ComputedRef<boolean>
  composerStatusExtra: MaybeRef<string>

  sessionUsage: MaybeRef<SessionUsageLike | null>
  queuedMessages: MaybeRef<QueuedMessagePreview[]>
  queuePaused: MaybeRef<boolean>
  queueBusy: MaybeRef<boolean>
  queueStopChoiceOpen: MaybeRef<boolean>
  queueAction: (action: 'pause' | 'resume' | 'clear' | 'remove', executionId?: string) => Promise<void>
  keepQueueStopped: () => void
  showComposerStopAction: MaybeRef<boolean>
  composerStopDisabled: MaybeRef<boolean>
  composerPrimaryDisabled: MaybeRef<boolean>
  handleComposerPrimaryAction: () => void
  handleComposerStopAction: () => void
  canSteerExternalAgent: ComputedRef<boolean>
  steerExternalAgent: () => Promise<void>
  aborting: MaybeRef<boolean>
  sending: MaybeRef<boolean>

  renameDialogOpen: MaybeRef<boolean>
  renameDraft: MaybeRef<string>
  renameBusy: MaybeRef<boolean>
  saveRename: () => void | Promise<void>
  clearDialogOpen: MaybeRef<boolean>
  clearDialogOptions: MaybeRef<Array<{ id: string; label: string; description: string }>>
  handleClearDialogSelect: (id: string) => void
  attachProjectDialogOpen: MaybeRef<boolean>
  attachProjectPath: MaybeRef<string>
  sessionDirectory: MaybeRef<string>
  sessionTitle: MaybeRef<string>
  addProjectAttachment: () => void | Promise<void>

  isStreamingAssistantMessage: (message: MessageRecordLike | null | undefined) => boolean
  handleForkFromMessage: (messageId: string) => void
  handleRevertFromMessage: (messageId: string, mode?: 'fork' | 'in_place', restoreFiles?: boolean) => void
  handleCopyMessage: (message: MessageRecordLike) => void
}
