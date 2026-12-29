<script setup lang="ts">
import { createFailedAttachmentDraftSlot } from './chat/failedAttachmentDrafts'
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useI18n } from 'vue-i18n'

import { useBotConversation } from './chat/useBotConversation'
import AcpWelcome from './chat/AcpWelcome.vue'
import ChatPageView from './chat/ChatPageView.vue'
import type { ChatPageViewContext } from './chat/chatPageViewContext'
import type { ComposerPickerKind } from './chat/composerPickerTypes'
import { useChatProfilePicker } from './chat/useChatProfilePicker'
import { settingsText as st } from '@/i18n/settingsText'
import { agentProfileDefaultsDestination } from '@/components/settings/settingsDestination'

import { deferKeyboardFocus } from '@/lib/deferredKeyboardFocus'
import { attachmentResourceKind, normalizeAttachmentMime } from '@/lib/attachmentMedia'
import { copyTextToClipboard } from '@/lib/clipboard'
import { apiJson } from '@/lib/api'
import { createSkillsClient } from '@/lib/skillsApi'
import {
  parseDirsSlashArgs,
  registerSessionWorkingDirectory,
  removeSessionWorkingDirectory,
} from '@/lib/workingDirectoriesApi'
import { promptForText } from '@/lib/appTextPrompt'
import { patchSessionIdInQuery, readSessionIdFromFullPath, readSessionIdFromQuery } from '@/app/navigation/sessionQuery'
import { useWorkspaceNavigation } from '@/app/navigation/useWorkspaceNavigation'
import { isEmbeddedWorkspacePaneContext } from '@/app/windowScope'
import { useChatStore } from '@/stores/chat'
import { useBtwStore } from '@/stores/btw'
import * as chatApi from '@/stores/chat/api'
import { useDirectoryStore } from '@/stores/directory'
import { useDirectorySessionStore } from '@/stores/directorySessionStore'
import { useSettingsStore } from '@/stores/settings'
import { useUiStore } from '@/stores/ui'
import { useToastsStore } from '@/stores/toasts'
import { useBotsStore } from '@/stores/bots'

import { useChatAttachments, type AttachedFile } from './chat/useChatAttachments'
import {
  createSkillReferenceAttachment,
  managedSkillCatalog,
  nativeSkillCatalog,
  type SkillCatalogEntry,
  skillCatalogKey,
  skillReferenceKeyFromAttachment,
} from './chat/skillReferences'
import { getComposerInput, type ComposerExpose, type ComposerInput, type ComposerSegment } from './chat/composerInput'
import { attachmentPlaceholder } from './chat/attachmentPlaceholder'
import { useChatScrollNav } from './chat/useChatScrollNav'
import { findVisibleAnchorElementForPart } from '@/composables/chat/transcriptScrollAnchor'
import { useChatComposerLayout } from './chat/useChatComposerLayout'
import { useChatModelSelection } from './chat/useChatModelSelection'
import { useChatCommands, matchSlashCommand, isExternalAgentCommandInvocation } from './chat/useChatCommands'
import type { BuiltInCommand, Command } from './chat/useChatCommands'
import { commandUsage, parseSlashInvocation } from './chat/chatCommandsCatalog'
import { isExternalAgentCompactCommand } from './chat/transcriptPartPresentation'
import { useChatSessionActions } from './chat/useChatSessionActions'
import { useChatRunUi } from './chat/useChatRunUi'
import { useChatTranscriptVim } from './chat/useChatTranscriptVim'
import { resolveTranscriptVimEnabled } from './chat/transcriptVimPreference'
import {
  composerLineEnd,
  composerLineStart,
  composerWordRangeAfter,
  composerWordRangeBefore,
  nextComposerGraphemeBoundary,
  nextComposerWordBoundary,
  previousComposerGraphemeBoundary,
  previousComposerWordBoundary,
} from './chat/composerWordNavigation'
import { useComposerPromptHistory } from './chat/composerPromptHistory'
import { useSessionPlan } from './chat/useSessionPlan'
import { conditionalJsonObserved } from '@/lib/conditionalJson'
import { invalidateResources } from '@/lib/resourceSync'
import { buildPlanToolInvocationRequest } from './chat/planViewerRequest'
import { openComposerInputMenu } from './chat/composerInputMenus'
import { formatTimeHM } from '@/i18n/intl'
import { transcriptProjectionLabels } from './chat/transcriptProjection'
import { useChatRenderBlocks } from './chat/useChatRenderBlocks'
import { queuedMessagePreviews } from './chat/queuedMessages'
import { restoredComposerText, restoredComposerFiles } from './chat/queuedComposer'
import { mergeRecalledComposerState, queuedEditorState, syncResourceComposerNode } from './chat/queuedEditor'
import { useChatMessageActions } from './chat/useChatMessageActions'
import { useAcpSessionStatus } from './chat/useAcpSessionStatus'
import { activityInitiallyExpandedForPart as resolveActivityInitiallyExpanded } from './chat/transcriptExpansion'
import { isAssistantMessageStreaming, isRunInFlight } from '@/lib/chatRunState'
import { isImeComposing } from '@/lib/imeKeyboard'
import { isStopRunShortcut } from './chat/chatShortcuts'
import { deriveSendRunConfig } from './chat/modelSendDefaults'
import { useWorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import type { OptionMenuGroup, OptionMenuItem } from '@/components/ui/optionMenu.types'
import type { TranscriptDisplayPart } from '@/components/chat/messageList.types'
import {
  listExternalAgents,
  manageNativeAgentSession,
  useExternalAgentCatalog,
} from '@/features/sessions/api/nativeAgentSessions'
import {
  formatExternalAgentLabel,
  sessionStateIsBusy,
  type ExternalAgentCommand,
  type ExternalAgentOptions,
  type ExternalAgentSuggestion,
  type MessageFold,
} from '@/types/chat'
import { isAcpSessionId, sessionApiPath } from '@/lib/acpSession'
import { hasAcpViewBinding, recoverAcpView, updateAcpViewBindingTitle } from '@/lib/acpViewRecovery'
import {
  ACP_NATIVE_COMPACT_COMMAND,
  acpSupportsNativeCompaction,
  estimateTranscriptTokens,
  guardContextMutation,
  guardInPlaceRewind,
  hasCompletedAssistantTurn,
  useCacheBustGuardPrefs,
  waitForSessionCompaction,
  type CacheBustMutationKind,
} from '@/lib/cacheBustGuard'
import { sessionWasDeleted } from '@/stores/chat/sessionMutationSync'
import type { JsonObject, JsonValue } from '@/types/json'
import type { PluginCommandResult } from '@/lib/pluginOperations'
import { useTranscriptPreferencesStore } from '@/stores/transcriptPreferences'

type OptionMenuExpose = {
  containsTarget?: (target: Node | null) => boolean
  focusSearch?: () => void
}

type OutgoingMessagePart =
  | { type: 'text'; text: string }
  | {
      type: 'activity'
      activity: {
        id: string
        provenance?: { content_hash: string }
        payload: {
          activity_type: 'resource'
          delivery?: 'reference' | 'model_input'
          kind: 'file' | 'image' | 'audio' | 'video' | 'pdf'
          reference:
            | { reference_type: 'workspace_path'; path: string }
            | { reference_type: 'artifact'; uri: string; sha256: string }
            | { reference_type: 'url'; url: string }
          name: string
          media_type?: string
          size_bytes?: number
        }
      }
    }

const route = useRoute()
const router = useRouter()
const chat = useChatStore()
const btw = useBtwStore()
const workspacePane = useWorkspacePaneContext()
const isVisibleWorkspacePane = computed(() => !workspacePane || workspacePane.isVisible.value)
watch(
  () => [chat.selectedSessionId, isVisibleWorkspacePane.value] as const,
  ([sid, visible], _previous, onCleanup) => {
    if (sid && visible) onCleanup(chat.retainSession(sid))
  },
  { immediate: true },
)

const isFocusedWorkspacePane = computed(() => !workspacePane || workspacePane.isFocused.value)

// Global selections are stored per workspace window.  This pane records its own
// session and message ids, so the scope has to be this pane's window: the active
// window is whichever pane is focused, which is not necessarily the one writing.
function paneWindowScope(): { windowId?: string } {
  const windowId = String(workspacePane?.windowId.value || '').trim()
  return windowId ? { windowId } : {}
}
const directoryStore = useDirectoryStore()
const directorySessions = useDirectorySessionStore()
const settings = useSettingsStore()
const ui = useUiStore()
const workspaceNavigation = useWorkspaceNavigation()
const toasts = useToastsStore()
const bots = useBotsStore()
const { t } = useI18n()
const bot = useBotConversation()
const isAcp = computed(() => route.path === '/acp')
const acpViewError = ref('')
const acpViewLoaded = ref(false)
const acpViewHydrating = ref(false)
const acpViewRecovering = ref(false)
const attemptedAcpRecoverySids = new Set<string>()
let acpRecoveryController: AbortController | null = null
let acpHydrationToken = 0

async function hydrateAcpViewSession(sid: string, isCurrent: () => boolean): Promise<void> {
  const token = ++acpHydrationToken
  const stillCurrent = () => token === acpHydrationToken && isCurrent()
  acpViewHydrating.value = true
  acpViewError.value = ''
  try {
    await chat.hydrateSession(sid, {
      ...paneWindowScope(),
      isCurrent: () => stillCurrent() && bot.ownsConversation(),
    })
    if (stillCurrent() && isAcp.value) {
      acpViewLoaded.value = true
      acpViewRecovering.value = false
    }
  } catch (failure: unknown) {
    if (!stillCurrent() || !isAcp.value) return
    const status = (failure as { status?: unknown })?.status
    if (status === 404) {
      const recovered = await tryRecoverExpiredAcpView(sid, () => stillCurrent() && isAcp.value)
      if (recovered || !stillCurrent() || !isAcp.value) return
    }
    acpViewError.value =
      status === 404 ? t('chat.nativeAgent.viewExpired') : failure instanceof Error ? failure.message : String(failure)
  } finally {
    if (token === acpHydrationToken) {
      acpViewHydrating.value = false
    }
  }
}

async function tryRecoverExpiredAcpView(expiredSid: string, isCurrent: () => boolean): Promise<boolean> {
  const sid = String(expiredSid || '').trim()
  if (
    !isAcp.value ||
    !isAcpSessionId(sid) ||
    sessionWasDeleted(sid) ||
    attemptedAcpRecoverySids.has(sid) ||
    !hasAcpViewBinding(sid)
  ) {
    return false
  }
  attemptedAcpRecoverySids.add(sid)
  acpRecoveryController?.abort()
  const controller = new AbortController()
  acpRecoveryController = controller
  acpViewRecovering.value = true
  acpViewError.value = ''
  try {
    const recovered = await recoverAcpView(sid, { signal: controller.signal })
    if (!isCurrent() || controller.signal.aborted) return true
    if (!recovered) {
      return false
    }
    const nextSid = recovered.sessionId
    const pendingDraft = chat.getComposerDraft(sid)
    if (pendingDraft && !chat.getComposerDraft(nextSid)) {
      chat.setComposerDraft(nextSid, pendingDraft)
      chat.setComposerDraft(sid, '')
    }
    // Capture before mutating workspace windows, because pane-scoped routes
    // reactively reflect `win.routeQuery` immediately.
    const routeMatchesExpiredSid =
      readSessionIdFromQuery(route.query) === sid || readSessionIdFromFullPath(route.fullPath) === sid
    const fullPathBefore = route.fullPath
    for (const win of ui.workspaceWindows) {
      if (win.mainTab === 'acp' && String(win.routeQuery?.sessionId || '').trim() === sid) {
        ui.setWorkspaceWindowRoutePath(win.id, '/acp')
        ui.setWorkspaceWindowRouteQuery(win.id, { ...win.routeQuery, sessionId: nextSid })
        if (recovered.title && !win.title) ui.setWorkspaceWindowTitle(win.id, recovered.title)
      }
    }
    if (routeMatchesExpiredSid && nextSid !== sid) {
      await router.replace({
        path: '/acp',
        query: patchSessionIdInQuery(route.query, nextSid),
      })
    }
    // If recovery reused the same view ID or the router navigation did not
    // change `route.fullPath`, re-hydrate directly so the view never stalls on
    // the loading screen waiting for a route watcher that will not fire.
    if (isCurrent() && !controller.signal.aborted && (nextSid === sid || route.fullPath === fullPathBefore)) {
      await hydrateAcpViewSession(nextSid, isCurrent)
    }
    return true
  } catch {
    return false
  } finally {
    if (acpRecoveryController === controller) {
      acpRecoveryController = null
      acpViewRecovering.value = false
    }
  }
}
function openAcpSidebar() {
  if (ui.isCompactLayout) ui.setSessionSwitcherOpen(true)
  else ui.setSidebarOpen(true, { preserveWidth: true })
}
const openBotEditor = () => {
  if (bot.botId.value) bots.open('edit', bot.botId.value)
}
watch(
  [bot.ready, () => route.query.editPersona],
  async ([ready, edit]) => {
    if (!ready || !bot.isBot.value || edit !== '1') return
    openBotEditor()
    if (route.path !== '/bot' || route.query.editPersona !== '1') return
    const { editPersona: _edit, ...query } = route.query
    await router.replace({ path: '/bot', query })
  },
  { flush: 'post' },
)
async function retryBotConversation() {
  const origin = document.activeElement
  const resolved = await bot.retry()
  if (!resolved) return
  // Binding a default can move the shell to an existing named tab and remount
  // this page. Keep the focus request tied to the resolved route, not its old ref.
  deferKeyboardFocus(() => {
    const url = new URL(window.location.href)
    if (
      url.pathname !== '/bot' ||
      url.searchParams.get('botId') !== resolved.bot_id ||
      url.searchParams.get('sessionId') !== String(resolved.session_id)
    )
      return null
    const windowId = url.searchParams.get('windowId')
    const surface = windowId
      ? document.querySelector(`[data-workspace-pane-window="${CSS.escape(windowId)}"]`)
      : document
    return (
      Array.from(surface?.querySelectorAll<HTMLElement>('[data-chat-input="true"]') || []).find(
        (element) => element.getClientRects().length > 0,
      ) || null
    )
  }, origin)
}
async function openBotProjects() {
  await router.push('/chat')
  if (ui.isCompactLayout) ui.setSessionSwitcherOpen(true)
  else ui.setSidebarOpen(true, { preserveWidth: true })
}
watch(
  () => route.fullPath,
  (_path, _previous, onCleanup) => {
    acpRecoveryController?.abort()
    acpViewError.value = ''
    acpViewLoaded.value = false
    acpViewHydrating.value = false
    acpViewRecovering.value = false
    if (route.path !== '/chat' && !isAcp.value) return
    const sid = readSessionIdFromQuery(route.query) || readSessionIdFromFullPath(route.fullPath)
    if (!sid || isAcp.value !== isAcpSessionId(sid)) return
    let current = true
    onCleanup(() => {
      current = false
    })
    if (isAcp.value) {
      void hydrateAcpViewSession(sid, () => current && isAcp.value)
      return
    }
    void chat
      .hydrateSession(sid, {
        ...paneWindowScope(),
        isCurrent: () => current && bot.ownsConversation(),
      })
      .catch(() => {})
  },
  { immediate: true },
)

watch(
  [isAcp, () => chat.selectedSessionId, () => chat.selectedSession, acpViewLoaded, acpViewError, acpViewRecovering],
  ([acp, sid, selected, loaded, err, recovering]) => {
    if (!acp || !sid || !isAcpSessionId(sid) || !loaded || selected || err || recovering) return
    if (sessionWasDeleted(sid)) return
    void tryRecoverExpiredAcpView(sid, () => isAcp.value && chat.selectedSessionId === sid).then((recovered) => {
      if (!recovered && isAcp.value && chat.selectedSessionId === sid && !chat.selectedSession) {
        acpViewError.value = String(t('chat.nativeAgent.viewExpired'))
      }
    })
  },
)

watch([isAcp, () => chat.selectedSessionId, () => chat.selectedSession?.title], ([acp, sid, title]) => {
  if (acp && sid && isAcpSessionId(sid) && title) {
    updateAcpViewBindingTitle(sid, title)
  }
})

const orphanDraft = ref('')
const draft = computed<string>({
  get() {
    const sid = chat.selectedSessionId
    if (!sid) return orphanDraft.value
    return chat.getComposerDraft(sid)
  },
  set(value) {
    const sid = chat.selectedSessionId
    if (!sid) {
      orphanDraft.value = value
      return
    }
    chat.setComposerDraft(sid, value)
  },
})
const sending = ref(false)
const failedDraftSlot = createFailedAttachmentDraftSlot()
const failedDraftVersion = ref(0)
const failedAttachmentDraft = computed(() => {
  void failedDraftVersion.value
  return failedDraftSlot.peek()
})
function restoreFailedAttachmentDraft() {
  const sid = chat.selectedSessionId
  if (!sid) return
  const restored = failedDraftSlot.take(sid, draft.value, attachedFiles.value)
  if (!restored) {
    toasts.push('info', String(t('chat.attachments.recoveryNeedsEmptyDraft')))
    return
  }
  clearAttachments()
  draft.value = restored.text
  attachedFiles.value = restored.files.map((file) => ({ ...file, state: 'ready' as const }))
  failedDraftVersion.value++
  if (restored.segments) void nextTick(() => composerRef.value?.restoreSegments?.(restored.segments!))
}
function discardFailedAttachmentDraft() {
  failedDraftSlot.discard()
  failedDraftVersion.value++
}

const composerRef = ref<ComposerExpose | null>(null)

const submittingAttachmentUrls = new Set<string>()
const attachments = useChatAttachments({
  toasts,
  composerRef,
  restoreText: (text) => {
    draft.value += text
  },
  retainedUrls: () => [
    ...submittingAttachmentUrls,
    ...[...attachmentDraftsBySession.values()].flatMap((files) =>
      files.flatMap((file) => (file.url ? [file.url] : [])),
    ),
    ...(failedDraftSlot.peek()?.files.flatMap((file) => (file.url ? [file.url] : [])) ?? []),
    ...(ui.isImageViewerOpen ? ui.imageViewerItems.map((item) => item.src) : []),
  ],
})
const {
  attachedFiles,
  pendingAttachments,
  attachmentsBusy,
  waitForAttachments,
  preparationErrorCount,
  attachmentGeneration,
  attachProjectDialogOpen,
  attachProjectPath,
  formatBytes,
  handleDrop,
  handlePaste,
  handleFileInputChange,
  removeAttachment,
  clearAttachments,
  openFilePicker,
  openProjectAttachDialog,
  addProjectAttachment,
} = attachments
const sessionDirectory = computed(() =>
  bot.isBot.value || (chat.selectedSessionId && (!chat.selectedSession || chat.selectedSession.workspace_id == null))
    ? ''
    : chat.selectedSessionDirectory || directoryStore.currentDirectory || '',
)
const skillCatalog = ref<SkillCatalogEntry[]>([])
const nativeSkills = computed(() => {
  const agent = chat.selectedSession?.external_agent
  return agent ? nativeSkillCatalog(agent, chat.selectedSessionExecution?.external_agent_commands ?? []) : []
})
const composerSkills = computed(() => [...nativeSkills.value, ...skillCatalog.value])
const skillCatalogLoading = ref(false)
let skillCatalogDirectory: string | null = null
let skillCatalogLoad: Promise<void> | null = null
let skillCatalogAbort: AbortController | null = null

function clearSkillCatalog() {
  skillCatalogAbort?.abort()
  skillCatalogAbort = null
  skillCatalogLoad = null
  skillCatalogDirectory = null
  skillCatalog.value = []
  skillCatalogLoading.value = false
}
watch([sessionDirectory, () => chat.selectedSessionId], clearSkillCatalog, { flush: 'sync' })
onBeforeUnmount(clearSkillCatalog)

function loadSkillCatalog(): Promise<void> {
  const directory = sessionDirectory.value
  const sessionId = chat.selectedSessionId || undefined
  if (skillCatalogLoad && skillCatalogDirectory === directory) return skillCatalogLoad
  skillCatalogAbort?.abort()
  const abort = new AbortController()
  skillCatalogAbort = abort
  skillCatalogDirectory = directory
  skillCatalog.value = []
  skillCatalogLoading.value = true
  skillCatalogLoad = (async () => {
    const workspace = !sessionId && directory ? await chatApi.resolveWorkspace(directory) : null
    if (abort.signal.aborted || sessionDirectory.value !== directory) return
    const response = await createSkillsClient(workspace?.id).listSkills(abort.signal, sessionId)
    if (abort.signal.aborted || sessionDirectory.value !== directory) return
    skillCatalog.value = managedSkillCatalog(response.skills)
  })()
    .catch(() => {
      if (!abort.signal.aborted && sessionDirectory.value === directory) {
        toasts.push('error', String(t('chat.skills.loadFailed')))
      }
    })
    .finally(() => {
      if (skillCatalogAbort !== abort) return
      skillCatalogLoading.value = false
      skillCatalogLoad = null
      skillCatalogAbort = null
    })
  return skillCatalogLoad
}

async function attachSkill(skillKey: string) {
  const sessionId = chat.selectedSessionId
  const directory = sessionDirectory.value
  const native = nativeSkills.value.find((item) => skillCatalogKey(item) === skillKey)
  const managed =
    skillCatalogDirectory === directory && !skillCatalogLoading.value
      ? skillCatalog.value.find((item) => skillCatalogKey(item) === skillKey)
      : undefined
  const skill = native ?? managed
  if (!skill) return
  if (attachedFiles.value.some((file) => skillReferenceKeyFromAttachment(file) === skillKey)) {
    await nextTick()
    getComposerInput(composerRef.value)?.focus()
    return
  }
  const count = attachedFiles.value.filter((file) => file.composerKind === 'skill_ref').length
  if (count >= 8) {
    toasts.push('info', String(t('chat.skills.countLimit', { count: 8 })))
    return
  }
  try {
    const reference = createSkillReferenceAttachment(skill)
    if (chat.selectedSessionId !== sessionId || sessionDirectory.value !== directory) return
    if (attachedFiles.value.some((file) => skillReferenceKeyFromAttachment(file) === skillKey)) return
    attachedFiles.value = [...attachedFiles.value, reference]
    await nextTick()
    getComposerInput(composerRef.value)?.focus()
  } catch {
    toasts.push('error', String(t('chat.skills.attachFailed')))
  }
}

const attachmentDraftsBySession = new Map<string, AttachedFile[]>()
watch(
  () => chat.selectedSessionId,
  (sid, previousSid) => {
    const previousKey = String(previousSid || '')
    if (attachedFiles.value.length) {
      attachmentDraftsBySession.set(
        previousKey,
        attachedFiles.value.map((file) => ({ ...file })),
      )
    } else {
      attachmentDraftsBySession.delete(previousKey)
    }
    clearAttachments({ preserve: true })
    attachedFiles.value = (attachmentDraftsBySession.get(String(sid || '')) || []).map((file) => ({ ...file }))
    attachmentDraftsBySession.delete(String(sid || ''))
  },
  { flush: 'sync' },
)

const editorFullscreen = ref(false)
const editorClosing = ref(false)

const attachmentsPanelOpen = ref(false)

const composerFullscreenActive = computed(() => editorFullscreen.value || editorClosing.value)
const sessionTitle = computed(() => {
  const s = asRecord(chat.selectedSession)
  const title = typeof s?.title === 'string' ? s.title.trim() : ''
  const slug = typeof s?.slug === 'string' ? s.slug.trim() : ''
  return title || slug
})

const workspaceChatTabTitle = computed(() => {
  const title = String(sessionTitle.value || '').trim()
  if (title) return title
  return String(t('nav.chat'))
})

const externalAgentCatalog = useExternalAgentCatalog()
const externalAgentLabel = computed(() => {
  const agent = chat.selectedSession?.external_agent
  return agent ? formatExternalAgentLabel(agent, externalAgentCatalog.value) : undefined
})
watch(
  () => chat.selectedSession?.external_agent,
  (agent) => {
    if (agent && !externalAgentCatalog.value.some((entry) => entry.id === agent)) {
      void listExternalAgents().catch(() => {})
    }
  },
  { immediate: true },
)

const workspaceAcpTabTitle = computed(() => {
  const title = String(sessionTitle.value || '').trim()
  if (title) return title
  if (isAcpSessionId(chat.selectedSessionId) && externalAgentLabel.value) return externalAgentLabel.value
  return String(t('nav.acp'))
})

watch(
  () => [route.path, route.query, workspaceChatTabTitle.value, workspaceAcpTabTitle.value, bot.name.value] as const,
  ([path, _query, chatTitle, acpTitle, botName]) => {
    if (path !== '/chat' && path !== '/bot' && path !== '/acp') return
    const nextTitle = path === '/bot' ? botName || String(t('bot.title')) : path === '/acp' ? acpTitle : chatTitle
    const scopedWindowId = String(workspacePane?.windowId.value || '').trim()
    if (scopedWindowId) {
      ui.setWorkspaceWindowTitle(scopedWindowId, nextTitle)
    } else {
      ui.setWorkspaceWindowTitleFromRoute(route.query, nextTitle)
    }
  },
  { immediate: true, deep: true },
)
const composerControlsRef = ref<HTMLDivElement | null>(null)
const composerPickerRef = ref<OptionMenuExpose | null>(null)
const composerPickerOpen = ref<null | ComposerPickerKind>(null)
const modelPickerQuery = ref('')
const thinkingPickerQuery = ref('')
const speedPickerQuery = ref('')

const pageRef = ref<HTMLElement | null>(null)
const composerBarRef = ref<HTMLElement | null>(null)
const transcriptSearchInputRef = ref<HTMLInputElement | null>(null)
const sideBusy = ref(false)
const schedulesOpen = ref(false)
const teamOpen = ref(false)
const workingDirectoriesOpen = ref(false)
const workingDirectoriesRevision = ref(0)
watch(
  () => chat.selectedSessionId,
  () => {
    schedulesOpen.value = false
    teamOpen.value = false
    workingDirectoriesOpen.value = false
  },
)
const agentParentId = computed(() => {
  const session = asRecord(chat.selectedSession)
  const parent = Number(session.parent_id)
  const isSubagent = session.is_subagent === true || session.relation_kind === 'subagent'
  return isSubagent && Number.isSafeInteger(parent) && parent > 0 ? String(parent) : null
})
const sideParentId = computed(() => {
  const context = asRecord(chat.getSessionExecution(chat.selectedSessionId)?.conversation)
  const parent = Number(context.parent_session_id)
  return context.mode === 'side' && Number.isSafeInteger(parent) && parent > 0 ? String(parent) : null
})
function openBtw(question = '') {
  const sessionId = chat.selectedSessionId
  if (!sessionId) return
  btw.open(sessionId, question)
  void nextTick(() => {
    if (chat.selectedSessionId === sessionId) scrollToBottom('smooth')
  })
}
async function navigateToSession(targetId: string, opts?: { title?: string }) {
  const id = String(targetId || '').trim()
  if (!id) return
  if (isAcpSessionId(id)) {
    const isEmbeddedWorkspacePane = isEmbeddedWorkspacePaneContext(route.query)
    if (isEmbeddedWorkspacePane) {
      await router.replace({
        path: '/acp',
        query: patchSessionIdInQuery(route.query, id),
      })
      await chat.selectSession(id)
    } else {
      await workspaceNavigation.openWorkspaceLocation('acp', {
        path: '/acp',
        query: { sessionId: id },
        title: opts?.title || undefined,
        matchKeys: ['sessionId'],
        reuseExisting: true,
      })
    }
    return
  }
  await chat.selectSession(id)
}
async function openSide(question = '') {
  const parent = chat.selectedSessionId
  if (!parent || sideBusy.value) return
  sideBusy.value = true
  try {
    const created = await chat.forkSession(parent, { conversation_mode: 'side' })
    if (!created?.id) throw new Error(t('chat.errors.sideConversationMissing'))
    // A slow fork must not pull the user out of a session they navigated to.
    if (chat.selectedSessionId === parent) await navigateToSession(created.id, { title: created.title || undefined })
    if (question.trim()) await chat.sendMessage(created.id, { text: question.trim() })
  } catch (error) {
    toasts.push('error', error instanceof Error ? error.message : String(error))
  } finally {
    sideBusy.value = false
  }
}
function returnFromSide() {
  if (sideParentId.value) void navigateToSession(sideParentId.value)
}

const modelTriggerRef = ref<HTMLElement | null>(null)
const profileTriggerRef = ref<HTMLElement | null>(null)
const thinkingTriggerRef = ref<HTMLElement | null>(null)
const speedTriggerRef = ref<HTMLElement | null>(null)

// Composer sizing + fullscreen layout.
const COMPOSER_DIVIDER_HIT_PX = 12
const composerShellHeight = ref(0)

let modelSelection: ReturnType<typeof useChatModelSelection>

type ModelSlugPickerOption = {
  value?: string
  label?: string
  providerId?: string
  adapterId?: string
  modelId?: string
  description?: string
}

function asRecord(value: JsonValue): JsonObject {
  return typeof value === 'object' && value !== null ? (value as JsonObject) : {}
}

function getRecord(value: JsonValue, key: string): JsonObject {
  const root = asRecord(value)
  const nested = root[key]
  return typeof nested === 'object' && nested !== null ? (nested as JsonObject) : {}
}

const previewCommandSessionId = computed(() =>
  chat.selectedSessionExecution?.external_agent_command_preview ? chat.selectedSessionId : null,
)
const agentCommandPreview = ref<{ sessionId: string; commands: ExternalAgentCommand[] }>()
const chatCommands = useChatCommands({
  draft,
  composerRef,
  composerPickerOpen,
  isBotSession: bot.isBot,
  externalAgent: computed(() => {
    const sessionId = chat.selectedSessionId
    const label = externalAgentLabel.value
    if (!sessionId || !label) return null
    const preview = agentCommandPreview.value
    const commands =
      previewCommandSessionId.value === sessionId && preview?.sessionId === sessionId
        ? preview.commands
        : (chat.selectedSessionExecution?.external_agent_commands ?? [])
    return { sessionId, label, commands }
  }),
  onSend: send,
  onCommandSelected: handleCommandSelected,
})

const {
  commands,
  filteredCommands,
  commandOpen,
  commandQuery,
  commandIndex,
  commandFocusSearch,
  loadCommands,
  openCommandPalette: openCommandPaletteBase,
  setCommandQuery: setCommandQueryBase,
  closeCommandPalette,
  selectCommand,
  handleCommandPaletteKeydown,
  handleDraftInput: handleDraftInputBase,
  handleDraftKeydown: handleDraftKeydownInner,
} = chatCommands

watch([previewCommandSessionId, commandOpen], ([sessionId, open], _previous, onCleanup) => {
  if (agentCommandPreview.value?.sessionId !== sessionId) agentCommandPreview.value = undefined
  if (!sessionId || !open || agentCommandPreview.value) return
  const controller = new AbortController()
  onCleanup(() => controller.abort())
  void apiJson<ExternalAgentOptions>(`${sessionApiPath(sessionId)}/agent-options`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ preview: true }),
    signal: controller.signal,
  })
    .then((options) => {
      if (!controller.signal.aborted) {
        agentCommandPreview.value = { sessionId, commands: options.preview_commands ?? [] }
      }
    })
    .catch(() => {
      // The native session publishes its own catalog once opened.
    })
})

const promptHistory = useComposerPromptHistory()
const {
  filteredEntries: filteredPromptHistoryEntries,
  open: promptHistoryOpen,
  query: promptHistoryQuery,
  activeIndex: promptHistoryIndex,
  focus: promptHistoryFocus,
  openHistory: openPromptHistory,
  closeHistory: closePromptHistory,
  updateQuery: updatePromptHistoryQuery,
  focusInput: focusPromptHistoryInput,
  focusResults: focusPromptHistoryResults,
  moveOlder: movePromptHistoryOlder,
  moveNewer: movePromptHistoryNewer,
  accept: acceptPromptHistory,
  record: recordPromptHistory,
} = promptHistory

function openCommandPalette(query = '', options: { focusSearch?: boolean } = {}) {
  if (acpSessionStatus.isReadOnly.value) return
  closePromptHistory()
  openCommandPaletteBase(query, options)
}

function setCommandQuery(value: string) {
  setCommandQueryBase(value)
}

function handleDraftInput() {
  handleDraftInputBase()
  ui.setGlobalSelection('chat-input', chat.selectedSessionId || 'composer', {
    ...paneWindowScope(),
    meta: { source: 'chat-composer-input' },
  })
}

modelSelection = useChatModelSelection({
  chat,
  composerPickerOpen,
  modelPickerQuery,
  onOpenComposerPicker: () => {
    closePromptHistory()
    openComposerInputMenu('picker', {
      closeAttachments: closeAttachmentsPanel,
      closePicker: closeComposerPickerMenu,
    })
  },
  commandOpen,
  commandFocusSearch,
  commandQuery,
  commandIndex,
})

const profilePicker = useChatProfilePicker({
  chat,
  open: composerPickerOpen,
  directory: () => sessionDirectory.value || directoryStore.currentDirectory,
  locallyBusy: () => sending.value || compactingSessionId.value === chat.selectedSessionId,
  close: closeComposerPickerMenu,
  openDefaults: (scope, targetSessionId) => {
    void router.push(agentProfileDefaultsDestination(scope, { targetSessionId }))
  },
})

const composerPickerTitle = computed(() => {
  if (composerPickerOpen.value === 'profile') return st('Agent profiles')
  if (composerPickerOpen.value === 'model') return String(t('chat.composer.picker.modelTitle'))
  if (composerPickerOpen.value === 'thinking') return String(t('chat.composer.picker.thinkingTitle'))
  if (composerPickerOpen.value === 'speed') return String(t('chat.composer.picker.speedTitle'))
  return String(t('chat.composer.picker.optionsTitle'))
})

const composerPickerSearchable = computed(() => {
  if (composerPickerOpen.value === 'profile') return profilePicker.searchable.value
  return Boolean(composerPickerOpen.value)
})

const composerPickerSearchPlaceholder = computed(() => {
  if (composerPickerOpen.value === 'profile') return st('Search profiles…')
  if (composerPickerOpen.value === 'model') return String(t('chat.composer.picker.searchModels'))
  if (composerPickerOpen.value === 'thinking') return String(t('chat.composer.picker.searchThinkingModes'))
  if (composerPickerOpen.value === 'speed') return String(t('chat.composer.picker.searchSpeedModes'))
  return String(t('chat.composer.picker.searchOptions'))
})

const composerPickerQuery = computed(() => {
  if (composerPickerOpen.value === 'profile') return profilePicker.query.value
  if (composerPickerOpen.value === 'model') return modelPickerQuery.value
  if (composerPickerOpen.value === 'thinking') return thinkingPickerQuery.value
  if (composerPickerOpen.value === 'speed') return speedPickerQuery.value
  return ''
})

function setComposerPickerQuery(value: string) {
  const next = String(value || '')
  if (composerPickerOpen.value === 'profile') {
    profilePicker.query.value = next
    return
  }
  if (composerPickerOpen.value === 'model') {
    modelPickerQuery.value = next
    return
  }
  if (composerPickerOpen.value === 'thinking') {
    thinkingPickerQuery.value = next
    return
  }
  if (composerPickerOpen.value === 'speed') {
    speedPickerQuery.value = next
  }
}

const composerPickerHelperText = computed(() =>
  composerPickerOpen.value === 'profile' ? profilePicker.helperText.value : '',
)

const composerPickerEmptyText = computed(() => {
  if (composerPickerOpen.value === 'profile') return st('No compatible profiles found.')
  if (composerPickerOpen.value === 'model') return String(t('chat.composer.picker.emptyModels'))
  if (composerPickerOpen.value === 'thinking') return String(t('chat.composer.picker.emptyThinkingModes'))
  if (composerPickerOpen.value === 'speed') return String(t('chat.composer.picker.emptySpeedModes'))
  return String(t('chat.composer.picker.emptyOptions'))
})

const composerPickerGroups = computed<OptionMenuGroup[]>(() => {
  if (composerPickerOpen.value === 'profile') return profilePicker.groups.value
  if (composerPickerOpen.value === 'model') {
    const groups: OptionMenuGroup[] = [
      {
        id: 'model-default',
        title: String(t('common.default')),
        collapsible: false,
        items: [
          {
            id: 'model:default',
            label: String(t('chat.composer.model.autoDefault')),
            description: String(t('chat.composer.model.autoDefaultDescription')),
            checked: modelSelection.modelSource.value === 'default',
            keywords: 'default runtime model',
          },
        ],
      },
    ]

    const byProvider = new Map<string, OptionMenuItem[]>()
    for (const opt of modelSelection.filteredModelSlugOptions.value as ModelSlugPickerOption[]) {
      const providerId = String(opt?.providerId || '').trim() || String(t('common.other'))
      const adapterId = String(opt?.adapterId || '').trim()
      const modelId = String(opt?.modelId || '').trim() || String(opt?.value || '').trim()
      const label = String(opt?.label || '').trim() || modelId
      const value = String(opt?.value || '').trim()
      if (!value) continue
      const list = byProvider.get(providerId) || []
      list.push({
        id: `model:${value}`,
        label: label || value,
        description: adapterId ? `${adapterId} / ${modelId}` : modelId,
        checked: value === modelSelection.selectedModelSlug.value,
        keywords: `${value} ${providerId} ${adapterId} ${modelId} ${label}`,
        monospace: true,
      })
      byProvider.set(providerId, list)
    }

    for (const providerId of Array.from(byProvider.keys()).sort((a, b) => a.localeCompare(b))) {
      groups.push({
        id: `provider:${providerId}`,
        title: providerId,
        subtitle: `${byProvider.get(providerId)?.length || 0} model(s)`,
        collapsible: true,
        items: byProvider.get(providerId) || [],
      })
    }

    return groups
  }

  if (composerPickerOpen.value === 'thinking') {
    const query = thinkingPickerQuery.value.trim().toLowerCase()
    const thinkingItems = modelSelection.thinkingModeOptions.value
      .filter((option) => {
        if (!query) return true
        return `${option.label} ${option.value} ${option.description}`.toLowerCase().includes(query)
      })
      .map((option) => ({
        id: `thinking:${option.value}`,
        label: option.label,
        description: option.description,
        checked: option.value === modelSelection.selectedThinkingMode.value,
        keywords: `${option.label} ${option.value} ${option.description}`,
      }))

    return [
      {
        id: 'thinking-default',
        title: String(t('common.default')),
        items: [
          {
            id: 'thinking:default',
            label: String(t('common.default')),
            description: String(t('chat.composer.model.defaultThinkingDescription')),
            checked: modelSelection.thinkingModeSource.value !== 'manual',
            keywords: 'default thinking mode',
          },
        ],
      },
      {
        id: 'thinking-modes',
        title: String(t('chat.composer.picker.thinkingTitle')),
        subtitle: String(t('chat.composer.picker.availableCount', { count: thinkingItems.length })),
        items: thinkingItems,
      },
    ]
  }

  if (composerPickerOpen.value === 'speed') {
    const query = speedPickerQuery.value.trim().toLowerCase()
    const speedItems = modelSelection.speedModeOptions.value
      .filter((option) => {
        if (!query) return true
        return `${option.label} ${option.value} ${option.description}`.toLowerCase().includes(query)
      })
      .map((option) => ({
        id: `speed:${option.value}`,
        label: option.label,
        description: option.description,
        checked: option.value === modelSelection.selectedSpeedMode.value,
        keywords: `${option.label} ${option.value} ${option.description}`,
      }))

    return [
      {
        id: 'speed-default',
        title: String(t('common.default')),
        items: [
          {
            id: 'speed:default',
            label: String(t('common.default')),
            description: String(t('chat.composer.model.defaultSpeedDescription')),
            checked: modelSelection.speedModeSource.value !== 'manual',
            keywords: 'default speed mode',
          },
        ],
      },
      {
        id: 'speed-modes',
        title: String(t('chat.composer.picker.speedTitle')),
        subtitle: String(t('chat.composer.picker.availableCount', { count: speedItems.length })),
        items: speedItems,
      },
    ]
  }

  return []
})

const composerPickerLoading = computed(() => {
  if (composerPickerOpen.value === 'profile') return profilePicker.loading.value
  return composerPickerOpen.value === 'model' && modelSelection.catalogLoading.value
})

const composerPickerRefreshable = computed(
  () => composerPickerOpen.value === 'model' || (composerPickerOpen.value === 'profile' && !profilePicker.saving.value),
)

function refreshComposerPickerOptions() {
  if (!composerPickerRefreshable.value) return
  if (composerPickerOpen.value === 'profile') {
    void profilePicker.load()
    return
  }
  void modelSelection.loadProvidersAndModels()
}

function closeComposerPickerMenu() {
  composerPickerOpen.value = null
  modelPickerQuery.value = ''
  thinkingPickerQuery.value = ''
  speedPickerQuery.value = ''
  profilePicker.query.value = ''
}

function closeAttachmentsPanel() {
  attachmentsPanelOpen.value = false
}

function applyPromptHistoryText(text: string | null) {
  if (!text) return
  // TUI restores a history entry as a fresh plain-text composer document and
  // places the cursor at its end. Do not run slash-command input handling here:
  // recalling a prompt must not unexpectedly open another palette.
  draft.value = text
  ui.setGlobalSelection('chat-input', chat.selectedSessionId || 'composer', {
    ...paneWindowScope(),
    meta: { source: 'chat-prompt-history-recall' },
  })
  setComposerCaret(text.length)
}

function selectPromptHistoryEntry(entry?: string) {
  if (entry !== undefined) {
    const index = filteredPromptHistoryEntries.value.indexOf(entry)
    if (index >= 0) promptHistoryIndex.value = index
  }
  applyPromptHistoryText(acceptPromptHistory())
}

function tryOpenPromptHistory(): boolean {
  if (attachedFiles.value.length > 0) {
    toasts.push('info', String(t('chat.composer.promptHistory.itemsHint')))
    return true
  }
  if (!openPromptHistory()) {
    toasts.push('info', String(t('chat.composer.promptHistory.empty')))
    return true
  }
  closeCommandPalette()
  closeComposerPickerMenu()
  closeAttachmentsPanel()
  return true
}

function handlePromptHistoryKeydown(event: KeyboardEvent): boolean {
  if (!promptHistoryOpen.value) return false
  if (event.defaultPrevented || isImeComposing(event)) return true

  const plain = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey
  if (event.key === 'Escape' && plain) {
    event.preventDefault()
    closePromptHistory()
    return true
  }
  if (event.key.toLowerCase() === 'c' && event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey) {
    event.preventDefault()
    closePromptHistory()
    return true
  }
  if (event.key === 'Enter') {
    if (plain) {
      event.preventDefault()
      selectPromptHistoryEntry()
    } else {
      // The history search owns Enter while it is open; it must never submit
      // the underlying composer through Ctrl/Cmd+Enter.
      event.preventDefault()
    }
    return true
  }
  if (event.key === 'ArrowDown' && plain) {
    event.preventDefault()
    if (promptHistoryFocus.value === 'input') focusPromptHistoryResults()
    else movePromptHistoryOlder()
    return true
  }
  if (event.key === 'ArrowUp' && plain) {
    event.preventDefault()
    if (promptHistoryFocus.value === 'results') movePromptHistoryNewer()
    else focusPromptHistoryInput()
    return true
  }
  if (['Home', 'End', 'PageUp', 'PageDown'].includes(event.key) && plain && promptHistoryFocus.value === 'results') {
    event.preventDefault()
    const last = Math.max(0, filteredPromptHistoryEntries.value.length - 1)
    promptHistoryIndex.value =
      event.key === 'Home'
        ? 0
        : event.key === 'End'
          ? last
          : Math.max(0, Math.min(last, promptHistoryIndex.value + (event.key === 'PageDown' ? 10 : -10)))
    return true
  }
  if (event.key.toLowerCase() === 'r' && event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey) {
    event.preventDefault()
    movePromptHistoryOlder()
    return true
  }
  if (event.key.toLowerCase() === 's' && event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey) {
    event.preventDefault()
    movePromptHistoryNewer(true)
    return true
  }

  // SearchPicker returns to its editor as soon as a non-navigation key is
  // pressed while the result list has focus. The Web search input stays the
  // DOM focus target, so only the logical focus state needs changing here.
  if (promptHistoryFocus.value === 'results') focusPromptHistoryInput()
  return true
}

async function setAttachmentsPanelOpen(next: boolean) {
  if (!next) {
    closeAttachmentsPanel()
    return
  }
  closePromptHistory()
  openComposerInputMenu('attachments', {
    closeAttachments: closeAttachmentsPanel,
    closePicker: closeComposerPickerMenu,
  })
  await nextTick()
  attachmentsPanelOpen.value = true
}

function toggleAttachmentsPanel() {
  if (acpSessionStatus.isReadOnly.value) return
  void setAttachmentsPanelOpen(!attachmentsPanelOpen.value)
}

function setComposerPickerOpen(next: boolean) {
  if (!next) closeComposerPickerMenu()
}

function handleComposerPickerSelect(item: OptionMenuItem) {
  const id = String(item.id || '')
  if (id === 'profile:settings') {
    void profilePicker.select(id)
    return
  }
  if (id.startsWith('profile:')) {
    const targetProfile = id === 'profile:restore' ? '' : id.slice('profile:select:'.length)
    const currentProfile = chat.selectedSessionExecution?.profile || ''
    const isDefault = Boolean(chat.selectedSessionExecution?.profile_is_default)
    if ((id === 'profile:restore' && isDefault) || (targetProfile && targetProfile === currentProfile)) {
      void profilePicker.select(id)
      return
    }
    const toLabel = String(item.label || targetProfile || t('common.default'))
    const summary = `${st('Agent profiles')}: ${currentProfile || st('Default')} → ${toLabel}`
    closeComposerPickerMenu()
    void guardActiveSessionMutation('profile', summary, async () => {
      await profilePicker.select(id)
    })
    return
  }
  if (id === 'model:default') {
    if (modelSelection.modelSource.value === 'default') {
      void modelSelection.chooseModelDefault()
      return
    }
    const summary = `${t('chat.composer.picker.modelTitle')}: ${modelSelection.modelStatusLabel.value} → ${t('chat.composer.model.autoDefault')}`
    void guardActiveSessionMutation('model', summary, async () => {
      await modelSelection.chooseModelDefault()
    })
    return
  }
  if (id === 'thinking:default') {
    void modelSelection.chooseThinkingModeDefault()
    return
  }
  if (id === 'speed:default') {
    void modelSelection.chooseSpeedModeDefault()
    return
  }
  if (id.startsWith('model:')) {
    const slug = id.slice('model:'.length)
    if (slug === modelSelection.selectedModelSlug.value) {
      void modelSelection.chooseModelSlug(slug)
      return
    }
    const summary = `${t('chat.composer.picker.modelTitle')}: ${modelSelection.modelStatusLabel.value} → ${item.label || slug}`
    void guardActiveSessionMutation('model', summary, () => {
      modelSelection.chooseModelSlug(slug)
    })
    return
  }
  if (id.startsWith('thinking:')) {
    const mode = id.slice('thinking:'.length)
    void modelSelection.chooseThinkingMode(mode)
    return
  }
  if (id.startsWith('speed:')) {
    const mode = id.slice('speed:'.length)
    void modelSelection.chooseSpeedMode(mode)
  }
}

const scrollNav = useChatScrollNav({
  chat,
  ui,
  composerFullscreenActive,
  composerShellHeight,
  composerDividerHitPx: COMPOSER_DIVIDER_HIT_PX,
})

const {
  loadingOlder,
  scrollEl,
  contentEl,
  bottomEl,
  isAtBottom,
  pendingInitialScrollSessionId,
  requestInitialScroll,
  scrollToBottom,
  scheduleScrollToBottom,
  scrollToBottomOnceAfterLoad,
  handleScroll,
  handleWheel,
  loadOlderAndPreserveViewport,
  runWithAnchorLock,
  enterAnchoredReading,
  navigableMessageIds,
  navIndex,
  navBottomOffset,
  navTotal,
  navTotalLabel,
  navCurrentOrdinal,
  navPrev,
  navNext,
  navToMessage,
} = scrollNav

const composerLayout = useChatComposerLayout({
  ui,
  editorFullscreen,
  editorClosing,
  composerFullscreenActive,
  composerShellHeight,
  pageRef,
  composerBarRef,
  scrollEl,
  composerRef,
  commandOpen,
  composerPickerOpen,
  modelPickerQuery,
  scrollToBottom,
})

const {
  composerTargetHeight,
  composerMaxHeight,
  composerSplitTopCollapsed,
  handleComposerResize,
  toggleEditorFullscreen,
  closeEditorFullscreen,
  applyComposerUserHeight,
  resetComposerHeight,
} = composerLayout

function composerTextarea(): ComposerInput | null {
  return getComposerInput(composerRef.value)
}

function setComposerCaret(position: number) {
  void nextTick(() => {
    const textarea = composerTextarea()
    if (!textarea) return
    textarea.focus()
    textarea.setSelectionRange(position, position)
  })
}

function applyComposerEdit(start: number, end: number, replacement: string, cursor: number) {
  const textarea = composerTextarea()
  const value = textarea?.value ?? ''
  if (start < 0 || end < start || end > value.length) return
  textarea?.setRangeText(replacement, start, end, 'end')
  setComposerCaret(cursor)
}

function handleComposerCursorKeydown(event: KeyboardEvent): boolean {
  const textarea = composerTextarea()
  if (!textarea || event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) return false

  const cursor = textarea.selectionStart ?? 0
  const selectionEnd = textarea.selectionEnd ?? cursor
  let target: number | null = null

  if (event.key === 'ArrowLeft') {
    target =
      cursor === selectionEnd
        ? previousComposerGraphemeBoundary(textarea.value, cursor)
        : Math.min(cursor, selectionEnd)
  } else if (event.key === 'ArrowRight') {
    target =
      cursor === selectionEnd ? nextComposerGraphemeBoundary(textarea.value, cursor) : Math.max(cursor, selectionEnd)
  } else if (event.key === 'Home') {
    target = composerLineStart(textarea.value, cursor)
  } else if (event.key === 'End') {
    target = composerLineEnd(textarea.value, cursor)
  }

  if (target === null) return false
  event.preventDefault()
  setComposerCaret(target)
  return true
}

function handleComposerWordKeydown(event: KeyboardEvent): boolean {
  const textarea = composerTextarea()
  if (!textarea) return false
  if (!event.altKey && !event.ctrlKey) return false
  if (event.shiftKey || event.metaKey) return false

  const cursor = textarea.selectionStart ?? 0
  const selectionEnd = textarea.selectionEnd ?? cursor
  const wordLeft = event.key === 'ArrowLeft' || (event.altKey && event.code === 'KeyB')
  const wordRight = event.key === 'ArrowRight' || (event.altKey && event.code === 'KeyF')

  if (wordLeft || wordRight) {
    event.preventDefault()
    const base = wordLeft ? Math.min(cursor, selectionEnd) : Math.max(cursor, selectionEnd)
    const target = wordLeft
      ? previousComposerWordBoundary(textarea.value, base)
      : nextComposerWordBoundary(textarea.value, base)
    setComposerCaret(target)
    return true
  }

  const deleteBackward = event.key === 'Backspace'
  const deleteForward = event.key === 'Delete'
  if (!deleteBackward && !deleteForward) return false

  event.preventDefault()
  if (cursor !== selectionEnd) {
    applyComposerEdit(cursor, selectionEnd, '', cursor)
    return true
  }
  const range = deleteBackward
    ? composerWordRangeBefore(textarea.value, cursor)
    : composerWordRangeAfter(textarea.value, cursor)
  if (range.start === range.end) return true
  applyComposerEdit(range.start, range.end, '', range.start)
  return true
}

function handleDraftKeydown(e: KeyboardEvent) {
  if (promptHistoryOpen.value) {
    handlePromptHistoryKeydown(e)
    return
  }
  if (composerFullscreenActive.value && e.key === 'Escape' && !commandOpen.value) {
    e.preventDefault()
    closeEditorFullscreen()
    return
  }
  const textarea = composerTextarea()
  if (
    !commandOpen.value &&
    e.key === 'ArrowUp' &&
    !e.ctrlKey &&
    !e.altKey &&
    !e.metaKey &&
    !e.shiftKey &&
    !e.isComposing &&
    textarea &&
    textarea.selectionStart === 0 &&
    textarea.selectionEnd === 0
  ) {
    tryOpenPromptHistory()
    e.preventDefault()
    return
  }
  if (handleComposerWordKeydown(e)) return
  if (handleComposerCursorKeydown(e)) return
  if (e.key === 'Enter' && !isImeComposing(e)) {
    if (e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && !commandOpen.value) {
      // Alt+Enter is the explicit send-now chord: steer an active run, or send
      // normally when idle. Other cases fall through to the normal send below.
      e.preventDefault()
      if (canSteerActiveRun.value) void steerActiveRun()
      else void send()
      return
    }
    if (!e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
      // The command palette owns Enter while it is open; otherwise plain Enter
      // sends when idle and queues behind active work when busy.
      if (commandOpen.value) {
        handleDraftKeydownInner(e)
        if (e.defaultPrevented) return
      }
      e.preventDefault()
      void send()
      return
    }
  }
  handleDraftKeydownInner(e)
}

const settingsData = computed<JsonObject>(() => asRecord(settings.data))
const transcriptPreferences = useTranscriptPreferencesStore()

const activityAutoCollapseOnIdle = computed(() => settingsData.value.chatActivityAutoCollapseOnIdle !== false)

function activityInitiallyExpandedForPart(part: TranscriptDisplayPart): boolean {
  return resolveActivityInitiallyExpanded(part, transcriptPreferences)
}

const showThinking = computed(() => settingsData.value.showReasoningTraces !== false)
const showTimestamps = computed(() => settingsData.value.showChatTimestamps !== false)

const renderBlocksApi = useChatRenderBlocks({
  chat,
  settings,
  showThinking,
  formatTime,
  // Row vocabulary follows the UI language; a runtime presentation title on
  // the part itself still wins over this fallback.
  labels: () => transcriptProjectionLabels(t),
})

const {
  renderBlocks,
  getTextParts,
  isReasoningPart,
  isMetaPart,
  activityExpandedByBlockKey,
  activityCollapseSignal,
  collapseAllActivities,
  isActivityExpanded,
  setActivityExpanded,
} = renderBlocksApi

function transcriptPartExpanded(part: TranscriptDisplayPart): boolean {
  return renderBlocksApi.transcriptPartExpanded(part, activityInitiallyExpandedForPart(part))
}

function setTranscriptPartExpanded(part: TranscriptDisplayPart, expanded: boolean) {
  setActivityExpanded(part.key, expanded)
}

function loadFoldedActivity(fold: MessageFold, all: boolean) {
  const sid = chat.selectedSessionId
  if (!sid) return
  const scroller = scrollEl.value
  const preferredAnchorEl = scroller ? findVisibleAnchorElementForPart(scroller, fold.anchorPartId) : null
  void runWithAnchorLock(
    () => chat.loadFoldedActivity(sid, fold, all, chat.transcriptPartPageSize),
    preferredAnchorEl,
  ).catch(() => {})
}

function setTranscriptPartPageSize(size: number) {
  chat.setTranscriptPartPageSize(size)
}

const sessionActions = useChatSessionActions({
  chat,
  toasts,
  sessionTitle,
  showThinking,
  copyToClipboard,
  onSessionForked: (newId) => navigateToSession(newId),
})

const {
  renameDialogOpen,
  renameDraft,
  renameBusy,
  compactBusy,
  clearBusy,
  compactingSessionId,
  openRenameDialog,
  saveRename,
  copyTranscript,
  exportTranscript,
  handleForkSession,
  handleCompactSession,
  handleClearSession,
} = sessionActions

// Clearing has two non-equivalent outcomes, so the command opens a chooser
// instead of picking one behind the user's back.
const clearDialogOpen = ref(false)
const clearDialogOptions = computed(() => [
  {
    id: 'history',
    label: String(t('chat.clearDialog.historyLabel')),
    description: String(t('chat.clearDialog.historyDescription')),
  },
  {
    id: 'context_only',
    label: String(t('chat.clearDialog.contextLabel')),
    description: String(t('chat.clearDialog.contextDescription')),
  },
])
function handleClearDialogSelect(id: string) {
  void handleClearSession(id === 'context_only' ? 'context_only' : 'history')
}

watch([failedDraftVersion, () => ui.isImageViewerOpen], attachments.releaseUnusedAttachmentUrls, {
  flush: 'post',
})

function restoreCancelledComposer(outcome: chatApi.CancellationOutcome, sessionId: string) {
  const execution = chat.getSessionExecution(sessionId)
  if (execution?.queue_paused && execution.queued_messages?.length && chat.selectedSessionId === sessionId) {
    stoppedQueueSessionId.value = sessionId
  }
  if (chat.selectedSessionId !== sessionId) return
  const document = outcome.restored_user_message
  if (document == null) return

  // Do not overwrite text or attachments entered while cancellation was in
  // flight. The server result remains authoritative for the transcript, but
  // the user's newer local draft takes precedence in the editor.
  if (String(draft.value || '').length > 0 || attachedFiles.value.length > 0) return

  draft.value = restoredComposerText(document)
  attachedFiles.value = restoredComposerFiles(document)
}

async function copyToClipboard(text: string | Promise<string>) {
  const ok = await copyTextToClipboard(text)
  if (!ok) throw new Error(t('common.copyFailed'))
}

const acpSessionStatus = useAcpSessionStatus({
  sessionId: computed(() => chat.selectedSessionId),
  externalAgent: computed(() => chat.selectedSession?.external_agent),
  session: computed(() => chat.selectedSession),
  workspaceId: computed(() => chat.selectedSession?.workspace_id),
  title: computed(() => chat.selectedSession?.title),
  isBusy: computed(
    () =>
      sending.value ||
      chat.selectedSessionState.kind === 'creating' ||
      chat.selectedSessionState.kind === 'awaiting_interaction' ||
      sessionStateIsBusy(chat.selectedSessionState),
  ),
})

const acpForkBusy = ref(false)
async function forkAcpSession() {
  const sid = chat.selectedSessionId
  if (!sid || !isAcpSessionId(sid) || acpForkBusy.value) return
  acpForkBusy.value = true
  try {
    const result = await manageNativeAgentSession(sid, { action: 'fork' })
    if (result.kind !== 'forked') return
    const newId = String(result.session_id)
    await navigateToSession(newId, { title: sessionTitle.value || externalAgentLabel.value || undefined })
    await nextTick()
    scrollToBottom('auto')
    toasts.push('success', String(t('chat.nativeAgent.forkedToast')))
  } catch (error) {
    toasts.push('error', error instanceof Error ? error.message : String(error))
  } finally {
    acpForkBusy.value = false
  }
}

function canForkMessage(messageId: string): boolean {
  if (!externalAgentLabel.value) return true
  if (acpSessionStatus.isReadOnly.value) return false
  return Boolean(String(messageId || '').trim())
}

function canRevertMessage(messageId: string): boolean {
  if (!externalAgentLabel.value) return true
  if (acpSessionStatus.isReadOnly.value) return false
  return Boolean(String(messageId || '').trim())
}

const revertInPlaceOnly = computed(
  () => Boolean(externalAgentLabel.value) && acpSessionStatus.rewindPointIds.value.size > 0,
)

const messageActions = useChatMessageActions({
  chat,
  toasts,
  route,
  router,
  sessionDirectory,
  draft,
  attachedFiles,
  clearAttachments,
  composerRef,
  getTextParts,
  copyToClipboard,
  scrollToBottom,
  onAcpForkFromMessage: async (sid, beforeMessageId) => {
    if (acpSessionStatus.forkPointIds.value.has(String(beforeMessageId))) {
      try {
        const result = await manageNativeAgentSession(sid, {
          action: 'fork',
          before_message_id: beforeMessageId,
        })
        if (result.kind === 'forked' && result.session_id) {
          return String(result.session_id)
        }
      } catch {
        // Older external agents or unrecognized per-turn cursors fall back to
        // Agena's local fork + prior-conversation handoff.
      }
    }
    const created = await chat.forkSession(sid, { at_message_id: beforeMessageId })
    return created && typeof created === 'object' && 'id' in created && typeof created.id === 'string'
      ? created.id
      : null
  },
  onAcpRewindFromMessage: async (sid, beforeMessageId) => {
    if (!acpSessionStatus.rewindPointIds.value.has(String(beforeMessageId))) {
      return false
    }
    await manageNativeAgentSession(sid, {
      action: 'rewind',
      before_message_id: beforeMessageId,
    })
    await chat.refreshMessages(sid, { replace: true, silent: true })
    await Promise.allSettled([chat.refreshExecutionStatus(sid, true), acpSessionStatus.refresh()])
    return true
  },
})

const { copiedMessageId, revertBusyMessageId, handleCopyMessage, handleForkFromMessage, handleRevertFromMessage } =
  messageActions

function isStreamingAssistantMessage(
  message:
    | {
        info?: { role?: string; runState?: string; finish?: string; error?: unknown }
      }
    | null
    | undefined,
): boolean {
  return isAssistantMessageStreaming(message?.info)
}

let commandPointerHandler: ((event: MouseEvent | TouchEvent) => void) | null = null
let chatStopShortcutHandler: ((event: KeyboardEvent) => void) | null = null
let chatFocusInHandler: ((event: FocusEvent) => void) | null = null
let chatPointerUpHandler: ((event: PointerEvent) => void) | null = null

function resolveMessageIdFromTarget(target: EventTarget | null): string {
  if (!(target instanceof Element)) return ''
  const anchor = target.closest<HTMLElement>('[id^="msg-"]')
  if (!anchor) return ''
  return String(anchor.id || '')
    .replace(/^msg-/, '')
    .trim()
}

function hasTextSelection(): boolean {
  const selection = window.getSelection()
  const text = selection ? String(selection.toString() || '').trim() : ''
  return text.length > 0
}

function formatTime(ms?: number): string {
  return formatTimeHM(ms)
}

const runUi = useChatRunUi({
  chat,
  directorySessions,
  toasts,
  modelSelection,
  draft,
  attachedFiles,
  pendingAttachments,
  sending,
  renderBlocks,
  onSend: send,
  onCancellation: restoreCancelledComposer,
  collapseAllActivities,
  activityAutoCollapseOnIdle,
  compacting: computed(() => compactingSessionId.value === chat.selectedSessionId),
  isExternalAgent: computed(() => Boolean(externalAgentLabel.value)),
  readOnly: acpSessionStatus.isReadOnly,
})

const queueBusy = ref(false)
const stoppedQueueSessionId = ref<string | null>(null)
const queuePaused = computed(() => Boolean(chat.selectedSessionExecution?.queue_paused))
const queueStopChoiceOpen = computed(
  () => stoppedQueueSessionId.value === chat.selectedSessionId && queuePaused.value && queuedMessages.value.length > 0,
)
function keepQueueStopped() {
  stoppedQueueSessionId.value = null
}

watch(
  () => chat.selectedSessionId,
  () => {
    stoppedQueueSessionId.value = null
  },
)

async function queueAction(action: 'pause' | 'resume' | 'clear' | 'remove', executionId = '') {
  const sid = chat.selectedSessionId
  if (!sid || queueBusy.value) return
  queueBusy.value = true
  try {
    if (action === 'remove') await chat.deleteQueuedMessage(sid, executionId)
    else await chat.updateMessageQueue(sid, action)
    if (action === 'resume') stoppedQueueSessionId.value = null
  } catch (error) {
    toasts.push('error', error instanceof Error ? error.message : String(error))
  } finally {
    queueBusy.value = false
  }
}

async function steerQueuedMessage(executionId: string) {
  const sid = chat.selectedSessionId
  if (!sid || !executionId || queueBusy.value || !canSteerQueuedMessage.value) return
  queueBusy.value = true
  try {
    await chat.steerQueuedMessage(sid, executionId)
    stoppedQueueSessionId.value = null
  } catch (error) {
    toasts.push('error', error instanceof Error ? error.message : String(error))
  } finally {
    queueBusy.value = false
  }
}

async function recallQueuedMessage(executionId: string) {
  const sid = chat.selectedSessionId
  if (!sid || !executionId || queueBusy.value) return
  queueBusy.value = true
  try {
    const snapshot = await chatApi.getQueuedMessageForEdit(sid, executionId)
    await chat.deleteQueuedMessage(sid, executionId)
    if (chat.selectedSessionId !== sid) return
    const recalled = queuedEditorState(snapshot.document)
    const currentSegments = composerRef.value?.getSegments?.() ?? []
    const merged = mergeRecalledComposerState(
      {
        text: draft.value,
        segments: currentSegments,
        files: attachedFiles.value,
      },
      recalled,
    )
    attachedFiles.value = merged.files
    draft.value = merged.text
    await nextTick()
    if (chat.selectedSessionId === sid) {
      composerRef.value?.restoreSegments?.(merged.segments)
      getComposerInput(composerRef.value)?.focus()
    }
  } catch (error) {
    toasts.push('error', error instanceof Error ? error.message : String(error))
  } finally {
    queueBusy.value = false
  }
}

const queuedMessages = computed(() =>
  queuedMessagePreviews(
    chat.messages,
    chat.selectedSessionExecution?.queued_messages ?? [],
    chat.selectedSessionState,
    queuePaused.value,
  ),
)

const {
  currentPhase,
  sessionUsage,
  showRunLoading,
  sessionEnded,
  aborting,
  canAbort,
  abortRun,
  showComposerStopAction,
  composerStopDisabled,
  composerPrimaryDisabled,
  handleComposerPrimaryAction,
  handleComposerStopAction,
} = runUi

const cacheGuardPrefs = useCacheBustGuardPrefs()
const acpCompactSubmitting = ref(false)
const sessionHasCompletedTurn = computed(() => hasCompletedAssistantTurn(chat.messages))

const acpNativeLinked = computed(() =>
  Boolean(chat.selectedSessionExecution && !chat.selectedSessionExecution.external_agent_command_preview),
)

const canCompactSession = computed(() => {
  const sid = chat.selectedSessionId
  if (!sid || !sessionHasCompletedTurn.value) return false
  if (externalAgentLabel.value) {
    if (acpSessionStatus.isReadOnly.value) return false
    return acpSupportsNativeCompaction(
      chat.selectedSession?.external_agent,
      chat.selectedSessionExecution?.external_agent_commands,
      acpNativeLinked.value,
    )
  }
  return true
})

const hasInFlightExternalCompaction = computed(() =>
  (chat.selectedSessionExecution?.external_agent_details?.compactions ?? []).some((item) => isRunInFlight(item.status)),
)

const compactingSession = computed(
  () =>
    acpCompactSubmitting.value ||
    compactBusy.value ||
    hasInFlightExternalCompaction.value ||
    (Boolean(chat.selectedSessionId) && compactingSessionId.value === chat.selectedSessionId),
)

function priorRunOptionsForCompaction(): chatApi.RunOptionsPayload {
  if (externalAgentLabel.value) return {}
  const cfg = deriveSendRunConfig({
    selectedProviderId: modelSelection.selectedProviderId.value,
    selectedAdapterId: modelSelection.selectedAdapterId.value,
    selectedModelId: modelSelection.selectedModelId.value,
    selectedThinkingMode: modelSelection.selectedThinkingMode.value,
    selectedSpeedMode: modelSelection.selectedSpeedMode.value,
    modelSource: modelSelection.modelSource.value,
    thinkingModeSource: modelSelection.thinkingModeSource.value,
    speedModeSource: modelSelection.speedModeSource.value,
  })
  const options: chatApi.RunOptionsPayload = {}
  if (cfg.providerID && cfg.modelID) {
    options.model = {
      provider_id: cfg.providerID,
      ...(cfg.adapterID ? { adapter_id: cfg.adapterID } : {}),
      model_id: cfg.modelID,
    }
  }
  if (cfg.thinkingMode) options.thinking_mode = cfg.thinkingMode
  if (cfg.speedMode) options.speed_mode = cfg.speedMode
  return options
}

async function compactCurrentSessionAndWait(sid: string, priorOptions?: chatApi.RunOptionsPayload): Promise<boolean> {
  if (!sid) return false
  if (externalAgentLabel.value) {
    acpCompactSubmitting.value = true
    try {
      await chat.sendMessage(sid, { text: ACP_NATIVE_COMPACT_COMMAND })
      const settled = await waitForSessionCompaction(sid, {
        shouldContinue: () => chat.selectedSessionId === sid,
      })
      if (chat.selectedSessionId === sid) {
        await Promise.allSettled([
          chat.refreshMessages(sid, { replace: true, silent: true }),
          chat.refreshExecutionStatus(sid, true),
          acpSessionStatus.refresh(),
        ])
      }
      return settled.ok
    } finally {
      acpCompactSubmitting.value = false
    }
  }
  await chat.compactSession(sid, priorOptions ?? priorRunOptionsForCompaction())
  const settled = await waitForSessionCompaction(sid, {
    shouldContinue: () => chat.selectedSessionId === sid,
  })
  if (chat.selectedSessionId === sid) {
    await Promise.allSettled([
      chat.refreshMessages(sid, { replace: true, silent: true }),
      chat.refreshExecutionStatus(sid, true),
    ])
  }
  return settled.ok
}

async function handleCompactCurrentSession() {
  const sid = chat.selectedSessionId
  if (!sid || compactingSession.value) return
  if (externalAgentLabel.value) {
    if (!canCompactSession.value) {
      toasts.push('info', String(t('chat.cacheGuard.acpCompactionUnavailable')))
      return
    }
    acpCompactSubmitting.value = true
    try {
      await chat.sendMessage(sid, { text: ACP_NATIVE_COMPACT_COMMAND })
      toasts.push('success', String(t('chat.toasts.compactionStarted')))
      const settled = await waitForSessionCompaction(sid, {
        shouldContinue: () => chat.selectedSessionId === sid,
      })
      if (chat.selectedSessionId === sid) {
        await Promise.allSettled([
          chat.refreshMessages(sid, { silent: true }),
          chat.refreshExecutionStatus(sid, true),
          acpSessionStatus.refresh(),
        ])
        if (!settled.ok && settled.reason !== 'cancelled') {
          toasts.push('error', String(t('chat.cacheGuard.compactionFailedAborted')))
        }
      }
    } catch (err) {
      toasts.push('error', err instanceof Error ? err.message : String(err))
    } finally {
      acpCompactSubmitting.value = false
    }
    return
  }
  await handleCompactSession()
}

async function handleRevertFromMessageGuarded(messageId: string, mode: 'fork' | 'in_place' = 'fork') {
  const effectiveInPlace = mode === 'in_place' || Boolean(externalAgentLabel.value)
  if (effectiveInPlace) {
    const idx = chat.messages.findIndex((entry) => String(entry.info.id) === String(messageId))
    const discardedTurns =
      idx >= 0 ? chat.messages.slice(idx + 1).filter((entry) => String(entry.info.role || '') === 'user').length : 0
    const isExt = Boolean(externalAgentLabel.value)
    const exactContext = sessionUsage.value?.tokensValue ?? null
    const estimatedTokens = isExt && !exactContext ? estimateTranscriptTokens(chat.messages) : null
    const decision = await guardInPlaceRewind({
      isExternalAgent: isExt,
      contextTokens: exactContext,
      estimatedContextTokens: estimatedTokens,
      lastCacheReadTokens: sessionUsage.value?.lastCacheReadTokens ?? null,
      lastCacheHitRate: sessionUsage.value?.lastCacheHitRate ?? null,
      discardedTurns,
      canFork: canForkMessage(messageId),
    })
    if (decision === 'cancelled') return
    if (decision === 'fork_instead') {
      await handleForkFromMessage(messageId)
      return
    }
  }
  await handleRevertFromMessage(messageId, mode)
}

async function guardActiveSessionMutation(
  mutationKind: CacheBustMutationKind,
  changeSummary: string,
  applyMutation: () => Promise<void> | void,
) {
  const sid = chat.selectedSessionId
  if (!sid) {
    await applyMutation()
    return 'applied' as const
  }
  const priorOptions = priorRunOptionsForCompaction()
  const isExt = Boolean(externalAgentLabel.value)
  const exactContext = sessionUsage.value?.tokensValue ?? null
  const estimatedTokens = isExt && !exactContext ? estimateTranscriptTokens(chat.messages) : null
  return guardContextMutation({
    sessionId: sid,
    mutationKind,
    changeSummary,
    isExternalAgent: isExt,
    hasCompletedTurn: sessionHasCompletedTurn.value,
    contextTokens: exactContext,
    estimatedContextTokens: estimatedTokens,
    lastCacheReadTokens: sessionUsage.value?.lastCacheReadTokens ?? null,
    lastCacheHitRate: sessionUsage.value?.lastCacheHitRate ?? null,
    supportsCompaction: canCompactSession.value && currentPhase.value === 'idle',
    notify: (kind, message) => toasts.push(kind, message),
    runCompactAndWait: () => compactCurrentSessionAndWait(sid, priorOptions),
    applyMutation,
  })
}

async function guardAcpOptionChange(change: {
  kind: string
  label: string
  fromLabel: string
  toLabel: string
  apply: () => Promise<void>
}) {
  if (acpSessionStatus.isReadOnly.value) return false
  // Only switching the ACP serving model invalidates the prompt cache.
  // Permission/approval modes, thought level, and other runtime options do not
  // alter the cached conversation prefix.
  if (change.kind !== 'model') {
    await change.apply()
    return
  }
  const summary = `${change.label}: ${change.fromLabel} → ${change.toLabel}`
  await guardActiveSessionMutation('acp_option', summary, change.apply)
}

async function updateAcpDirectoriesGuarded(directories: string[]): Promise<string[]> {
  const current = acpSessionStatus.additionalDirectories.value
  const normalize = (list: readonly string[]) => [...new Set(list.map((item) => item.trim()).filter(Boolean))].sort()
  const prevNorm = normalize(current)
  const nextNorm = normalize(directories)
  if (prevNorm.length === nextNorm.length && prevNorm.every((item, index) => item === nextNorm[index])) {
    return current
  }
  let result = current
  const summary = `${t('chat.nativeAgent.directories')} (${directories.length})`
  await guardActiveSessionMutation('acp_directories', summary, async () => {
    result = await acpSessionStatus.updateDirectories(directories)
  })
  return result
}

const canSteerActiveRun = computed(
  () =>
    !acpSessionStatus.isReadOnly.value &&
    showComposerStopAction.value &&
    Boolean(draft.value.trim() || attachedFiles.value.length > 0 || pendingAttachments.value.length > 0) &&
    !sending.value,
)

const canSteerQueuedMessage = computed(
  () => !acpSessionStatus.isReadOnly.value && showComposerStopAction.value && !sending.value,
)

const externalAgentSuggestions = computed(
  () => chat.selectedSessionExecution?.external_agent_details?.suggestions ?? [],
)

const canFillExternalAgentSuggestion = computed(
  () =>
    Boolean(externalAgentLabel.value) &&
    !acpSessionStatus.isReadOnly.value &&
    bot.ownsConversation() &&
    !sending.value &&
    !draft.value &&
    attachedFiles.value.length === 0 &&
    pendingAttachments.value.length === 0,
)

async function fillExternalAgentSuggestion(suggestion: ExternalAgentSuggestion) {
  const sid = chat.selectedSessionId
  if (
    !canFillExternalAgentSuggestion.value ||
    !chat.selectedSessionExecution?.external_agent_details?.suggestions?.includes(suggestion)
  )
    return
  const document: JsonValue[] = suggestion.prompt.map((block) =>
    block.type === 'text'
      ? block
      : {
          type: 'activity',
          activity: {
            id: globalThis.crypto.randomUUID(),
            payload: {
              activity_type: 'resource',
              kind: 'url',
              reference: { reference_type: 'url', url: block.uri },
              name: block.name,
              ...(block.mimeType === undefined ? {} : { media_type: block.mimeType }),
              ...(block.size === undefined ? {} : { size_bytes: block.size }),
            },
          },
        },
  )
  const { text, segments, files } = queuedEditorState(document)
  draft.value = text
  attachedFiles.value = files
  await nextTick()
  if (chat.selectedSessionId === sid) {
    composerRef.value?.restoreSegments?.(segments)
    getComposerInput(composerRef.value)?.focus()
  }
}

async function steerActiveRun() {
  if (!canSteerActiveRun.value) return
  await submitComposer('steer')
}

// Vim mode is a browser preference: desktop defaults to on, mobile to off. The
// focused-pane gate stays on top so embedded panes keep one keyboard owner.
const transcriptVimEnabled = computed(() =>
  resolveTranscriptVimEnabled(settings.data?.chatTranscriptVim, ui.isMobileDevice),
)

const transcriptVim = useChatTranscriptVim({
  enabled: computed(() => transcriptVimEnabled.value && isFocusedWorkspacePane.value),
  pageRef,
  scrollEl,
  composerRef,
  searchInputRef: transcriptSearchInputRef,
  selectedSessionId: computed(() => chat.selectedSessionId),
  renderBlocks,
  draft,
  clearComposer: () => {
    draft.value = ''
    clearAttachments()
  },
  canAbort,
  abortRun,
  toggleHelp: () => ui.toggleHelpDialog(),
  openPlan: () => {
    if (!chat.selectedSessionId) {
      toasts.push('info', String(t('chat.planViewer.requiresSession')))
      return
    }
    openPlanViewer()
  },
  togglePart: setTranscriptPartExpanded,
  isPartExpanded: transcriptPartExpanded,
  toasts,
})

const {
  modeLabel: transcriptVimModeLabel,
  commandLabel: transcriptVimCommandLabel,
  searchOpen: transcriptSearchOpen,
  searchQuery: transcriptSearchQuery,
  searchSummary: transcriptSearchSummary,
  selectNode: selectTranscriptNode,
  isNodeSelected: isTranscriptNodeSelected,
  isNodeSearchMatch: isTranscriptNodeSearchMatch,
  setSearchQuery: setTranscriptSearchQuery,
  handleSearchKeydown: handleTranscriptSearchKeydown,
  openSearch: openTranscriptSearch,
  jumpSearch: jumpTranscriptSearch,
  closeSearch: closeTranscriptSearch,
} = transcriptVim

// A single session-owned read feeds both the inline document and progress chip.
const {
  viewer: planViewer,
  expanded: planViewerOpen,
  visible: planVisible,
} = useSessionPlan(
  () => chat.selectedSessionId,
  () => currentPhase.value !== 'idle',
  () => [chat.messages.length, currentPhase.value],
  async (sessionId, tool, input, signal, read) => {
    const body = buildPlanToolInvocationRequest(sessionId, tool, input)
    if (!body) throw new Error(String(t('chat.planViewer.requiresSession')))
    const resource = `session:${body.session_id}:plan`
    if (tool === 'get') {
      const { value, observation } = await conditionalJsonObserved<Record<string, JsonValue>>(
        resource,
        `${sessionApiPath(body.session_id)}/plan`,
        { signal },
        read?.force,
      )
      read?.observe(observation)
      return value
    }
    const result = await apiJson<Record<string, JsonValue>>('/api/v1/plugins/tools/invoke', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal,
    })
    invalidateResources([resource])
    return result
  },
)

function openPlanViewer() {
  const sessionId = chat.selectedSessionId
  if (!sessionId) return
  planViewerOpen.value = true
  void nextTick(() => {
    if (chat.selectedSessionId === sessionId) scrollToBottom('smooth')
  })
}

const composerStatusExtra = computed(() => {
  const parts: string[] = []
  if (chat.messagesLoading) parts.push(String(t('chat.composer.status.loading')))
  if (commandOpen.value) parts.push(`${String(t('chat.composer.status.slash'))} /${commandQuery.value}`)
  return parts.join('  |  ')
})

const composerBottomRightStatus = computed(() => planViewer.snapshot.value?.progress || '')

function handleSessionActionRequest(actionId: string) {
  switch (actionId) {
    case 'rename':
      openRenameDialog()
      break
    case 'fork':
      if (externalAgentLabel.value) void forkAcpSession()
      else void handleForkSession()
      break
    case 'copy-transcript':
      void copyTranscript()
      break
    case 'export-transcript':
      void exportTranscript()
      break
    case 'compact':
      void handleCompactCurrentSession()
      break
    case 'clear':
      clearDialogOpen.value = true
      break
    case 'attach-local':
      openFilePicker()
      break
    case 'attach-project':
      openProjectAttachDialog()
      break
    default:
      break
  }
}

watch(
  () => chat.selectedSessionId,
  (sid) => {
    const selectedSid = String(sid || '').trim()
    if (selectedSid) {
      ui.setGlobalSelection('chat-session', selectedSid, {
        ...paneWindowScope(),
        meta: { source: 'chat-page-session-watch' },
      })
    }
    requestInitialScroll(chat.selectedSessionId)

    // Existing sessions restore their model and run modes from the server execution context.
    // New sessions remain unassigned until the user selects a model.
    modelSelection.resetSelectionForSessionSwitch()
    modelSelection.applySessionSelection()
    activityExpandedByBlockKey.value = {}
    activityCollapseSignal.value += 1
    navIndex.value = Math.max(0, navigableMessageIds.value.length - 1)
    revertBusyMessageId.value = ''
    editorFullscreen.value = false
    editorClosing.value = false
    applyComposerUserHeight()

    // Ensure chips reflect the session's resolved run config even when messages are cached
    // and no reactive length change occurs.
    modelSelection.applySessionSelection()
  },
)

// Single entry/session-switch bottom landing: keep it post-flush to avoid racing DOM.
watch(
  () => [
    pendingInitialScrollSessionId.value,
    scrollEl.value,
    contentEl.value,
    bottomEl.value,
    chat.messagesLoading,
    chat.messages.length,
  ],
  () => {
    const sid = pendingInitialScrollSessionId.value
    if (!sid) return
    void scrollToBottomOnceAfterLoad(sid)
  },
  { flush: 'post' },
)

watch(
  () => chat.messages.length,
  () => {
    if (isAtBottom.value) {
      navIndex.value = Math.max(0, navigableMessageIds.value.length - 1)
    }
  },
)

function attachmentBase64(dataUrl: string): string {
  const match = /^data:[^,]*;base64,([a-z0-9+/=\s]+)$/i.exec(String(dataUrl || '').trim())
  const data = match?.[1]?.replace(/\s+/g, '') || ''
  if (!data) throw new Error(t('chat.errors.attachmentDataNotBase64'))
  return data
}

function workspaceRelativePath(inputPath: string, workspaceRoot: string): string {
  const path = String(inputPath || '')
    .trim()
    .replace(/\\/g, '/')
  const root = String(workspaceRoot || '')
    .trim()
    .replace(/\\/g, '/')
    .replace(/\/+$/, '')
  if (!path) throw new Error(t('chat.errors.attachmentPathEmpty'))

  if (root && (path === root || path.startsWith(`${root}/`))) {
    const relative = path.slice(root.length).replace(/^\/+/, '')
    if (!relative) throw new Error(t('chat.errors.workspaceRootNotAttachable'))
    return relative
  }
  if (path.startsWith('/') || /^[a-z]:\//i.test(path)) {
    throw new Error(t('chat.errors.attachmentOutsideWorkspace'))
  }
  return path.replace(/^\.\//, '')
}

/**
 * Build the submitted body from the composer document.
 *
 * Every inline attachment keeps its text position as a bracketed placeholder
 * (the same bracket vocabulary the TUI composer document uses) and is submitted
 * as its own part instead of splitting the surrounding text, so the message the
 * transcript renders is the text the user typed. Only outer whitespace is
 * trimmed, matching the previous plain-text composer behavior, and attachments
 * the editor has not rendered as a chip yet are still included - their part and
 * their placeholder follow the same order.
 */
function composeOutgoingText(
  segments: ComposerSegment[],
  files: AttachedFile[],
  fileFallbackLabel: string,
): { text: string; typedText: string; attachmentIds: string[] } {
  const ordered: ComposerSegment[] = segments.map((part) => ({ ...part }))
  const filesById = new Map(files.map((file) => [file.id, file]))
  for (const file of files) {
    if (!ordered.some((part) => part.type === 'attachment' && part.id === file.id)) {
      ordered.push({ type: 'attachment', id: file.id })
    }
  }
  const first = ordered[0]
  const last = ordered[ordered.length - 1]
  if (first?.type === 'text') first.text = first.text.trimStart()
  if (last?.type === 'text') last.text = last.text.trimEnd()
  const attachmentIds: string[] = []
  let text = ''
  let typedText = ''
  for (const segment of ordered) {
    if (segment.type === 'text') {
      text += segment.text
      typedText += segment.text
      continue
    }
    const file = filesById.get(segment.id)
    if (!file) continue
    attachmentIds.push(file.id)
    // The ordinal is the attachment's 1-based position in this message; the
    // transcript numbers its attachment rows by the same rule, so `#2` in the
    // text and `#2` above it always mean the same attachment.
    text += attachmentPlaceholder(file.pastePreview ?? file.filename, {
      fallback: fileFallbackLabel,
      ordinal: attachmentIds.length,
    })
  }
  return { text, typedText, attachmentIds }
}

function resourceComposerNode(input: {
  sha256?: string
  delivery?: 'reference' | 'model_input'
  path: string
  filename: string
  mime: string
  size?: number
}): OutgoingMessagePart {
  const mediaType = normalizeAttachmentMime(String(input.mime || ''), input.filename || input.path)
  const inline = input.path.startsWith('data:application/octet-stream;base64,')
  return {
    type: 'activity',
    activity: {
      id: globalThis.crypto.randomUUID(),
      ...(input.sha256 ? { provenance: { content_hash: input.sha256 } } : {}),
      payload: {
        activity_type: 'resource',
        delivery: inline ? 'model_input' : input.delivery || 'reference',
        kind: attachmentResourceKind(mediaType, input.filename || input.path),
        reference: inline
          ? { reference_type: 'url', url: input.path }
          : { reference_type: 'workspace_path', path: input.path },
        name: input.filename,
        ...(mediaType ? { media_type: mediaType } : {}),
        ...(typeof input.size === 'number' ? { size_bytes: input.size } : {}),
      },
    },
  }
}

function commandSessionId(): string | null {
  const sid = String(chat.selectedSessionId || '').trim()
  return sid || null
}

/**
 * A command that documents no usage takes no arguments, so anything typed
 * after it is a mistake worth reporting rather than silently dropping.
 */
function commandHasUnexpectedArguments(command: BuiltInCommand, args: string): boolean {
  return !command.usage && Boolean(args.trim())
}

function parsePullRequestArguments(raw: string): {
  title: string
  body?: string
  base?: string
  head?: string
} | null {
  const input = String(raw || '').trim()
  if (!input) return null
  const optionPattern = /\s+--(body|base|head)\s+/g
  const first = input.search(optionPattern)
  const title = (first < 0 ? input : input.slice(0, first)).trim()
  if (!title) return null

  const output: { title: string; body?: string; base?: string; head?: string } = { title }
  const options = first < 0 ? '' : input.slice(first).trim()
  const matcher = /--(body|base|head)\s+(.+?)(?=\s+--(?:body|base|head)\s+|$)/g
  let match: RegExpExecArray | null
  while ((match = matcher.exec(options))) {
    const key = match[1] as 'body' | 'base' | 'head'
    const value = String(match[2] || '').trim()
    if (!value) return null
    output[key] = value
  }
  // Reject unknown flags and malformed options instead of creating a PR with
  // silently discarded input.
  const rest = options.replace(matcher, '').trim()
  if (rest) return null
  return output
}

async function submitPromptFromCommand(prompt: string) {
  const value = String(prompt || '').trim()
  if (!value) return
  draft.value = value
  await send()
}

async function executeBuiltInCommand(command: BuiltInCommand, rawArgs = ''): Promise<void> {
  const args = String(rawArgs || '').trim()
  if (commandHasUnexpectedArguments(command, args)) {
    toasts.push('error', `Usage: ${commandUsage(command)}`)
    return
  }

  const sid = commandSessionId()
  // Dispatch on the action the catalog declared, not on the slash spelling:
  // the server owns the spelling and may rename it without a client release.
  switch (command.action) {
    case 'help':
      ui.toggleHelpDialog()
      return
    case 'commands':
      openCommandPalette('')
      return
    case 'new':
      if (isAcp.value) openAcpSidebar()
      else await chat.createSession()
      return
    case 'sessions':
      if (isAcp.value) openAcpSidebar()
      else ui.setSessionSwitcherOpen(true)
      return
    case 'rewind': {
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'rewind' }))
        return
      }
      if (acpSessionStatus.isReadOnly.value) return
      // `/rewind [message_id] [in-place]` — in-place truncates this session
      // instead of branching, matching the message action's second choice.
      const tokens = args.split(/\s+/).filter(Boolean)
      let mode: 'fork' | 'in_place' = 'fork'
      if (tokens.at(-1) === 'in-place') {
        mode = 'in_place'
        tokens.pop()
      }
      const requested =
        tokens.join(' ').trim() ||
        (await promptForText({
          title: String(t('chat.commandPalette.rewindPromptTitle')),
          placeholder: String(t('chat.commandPalette.rewindPromptPlaceholder')),
        })) ||
        ''
      if (!requested) return
      if (!/^\d+$/.test(requested.trim())) {
        toasts.push('error', t('chat.errors.messageIdRequired'))
        return
      }
      await handleRevertFromMessageGuarded(requested.trim(), mode)
      return
    }
    case 'rename':
      if (acpSessionStatus.isReadOnly.value) return
      openRenameDialog()
      return
    case 'integrations':
      await router.push({ path: '/integrations', query: sid ? { source: sid } : {} })
      return
    case 'bot':
      await router.push('/bot')
      return
    case 'assistant':
      if (bot.isBot.value) {
        openBotEditor()
        break
      }
      await router.push({ path: '/assistant', query: sid ? { source: sid } : {} })
      return
    case 'timeline':
      if (sid) openTranscriptSearch(true)
      else toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'timeline' }))
      return
    case 'settings':
      await router.push('/settings')
      return
    case 'model':
      await modelSelection.toggleComposerPicker('model')
      return
    case 'commit': {
      if (!args) {
        toasts.push('error', `Usage: ${commandUsage(command)}`)
        return
      }
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'commit' }))
        return
      }
      const workspace = await chat.resolveSessionWorkspace(sid)
      const result = await apiJson<JsonValue>('/api/v1/git/commits', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ workspace_id: workspace.id, message: args }),
      })
      const record = asRecord(result)
      const commit = typeof record.commit === 'string' ? record.commit.slice(0, 12) : ''
      toasts.push('success', commit ? `Created commit ${commit}.` : 'Commit created.')
      return
    }
    case 'pr': {
      const parsed = parsePullRequestArguments(args)
      if (!parsed) {
        toasts.push('error', `Usage: ${commandUsage(command)}`)
        return
      }
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'pr' }))
        return
      }
      const workspace = await chat.resolveSessionWorkspace(sid)
      const result = await apiJson<JsonValue>('/api/v1/git/pull-requests', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ workspace_id: workspace.id, ...parsed }),
      })
      const url = String(asRecord(result).url || '').trim()
      if (url) window.open(url, '_blank', 'noopener,noreferrer')
      toasts.push('success', url ? `Pull request created: ${url}` : 'Pull request created.')
      return
    }
    case 'export':
      await exportTranscript()
      return
    case 'pager':
      toasts.push('info', t('chat.toasts.pagerUnsupported'))
      return
    case 'continue':
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'continue' }))
        return
      }
      await chat.continueSession(sid)
      toasts.push('success', t('chat.toasts.sessionContinuationStarted'))
      return
    case 'stop':
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'stop' }))
        return
      }
      if (!canAbort.value) {
        toasts.push('info', String(t('chat.toasts.noActiveRun')))
        return
      }
      await abortRun()
      return
    case 'compact':
      await handleCompactCurrentSession()
      return
    case 'clear':
      if (acpSessionStatus.isReadOnly.value) return
      clearDialogOpen.value = true
      return
    case 'attach':
    case 'image':
      openFilePicker()
      return
    case 'favorite':
    case 'hub':
    case 'lineage':
      toasts.push('info', `/${command.name} is available in the terminal client.`)
      return
    case 'edit':
      toggleEditorFullscreen()
      return
    case 'copy':
      await copyTranscript()
      return
    case 'copy-message': {
      const lastAssistant = [...chat.messages].reverse().find((message) => message.info?.role === 'assistant')
      if (lastAssistant) handleCopyMessage(lastAssistant)
      else toasts.push('info', t('chat.toasts.noAssistantMessageLoaded'))
      return
    }
    case 'copy-visible': {
      const visible = String(contentEl.value?.innerText || '').trim()
      if (!visible) toasts.push('info', t('chat.toasts.noVisibleTranscript'))
      else await copyToClipboard(visible)
      return
    }
    case 'fork':
      if (externalAgentLabel.value || (sid && isAcpSessionId(sid))) {
        await forkAcpSession()
      } else {
        await handleForkSession()
      }
      return
    case 'side':
      await openSide(args)
      return
    case 'btw':
      openBtw(args)
      return
    case 'children': {
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'children' }))
        return
      }
      const parentId = Number(sid)
      if (!Number.isSafeInteger(parentId) || parentId <= 0) {
        toasts.push('info', t('chat.toasts.noChildSessions'))
        return
      }
      const page = await chatApi.listSessions({ parentId, limit: 100, excludeSubagents: false })
      if (page.sessions.length === 1) {
        await navigateToSession(page.sessions[0]!.id, { title: page.sessions[0]!.title || undefined })
      }
      else if (page.sessions.length > 1) {
        ui.setSessionSwitcherOpen(true)
        toasts.push('info', `${page.sessions.length} child sessions are available in the session switcher.`)
      } else toasts.push('info', t('chat.toasts.noChildSessions'))
      return
    }
    case 'parent': {
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'parent' }))
        return
      }
      const parent = Number(asRecord(chat.selectedSession).parent_id)
      if (!Number.isSafeInteger(parent) || parent <= 0) {
        toasts.push('info', t('chat.toasts.noParentSession'))
        return
      }
      await navigateToSession(String(parent))
      return
    }
    case 'diagnostics':
      toasts.push('info', `Session ${sid || 'none'} state: ${chat.selectedSessionState.kind}.`)
      return
    case 'status': {
      const usage = sessionUsage.value
      const tokens = usage ? ` · ${usage.percentUsed !== null ? `${usage.percentUsed}%` : usage.tokensLabel}` : ''
      toasts.push('info', `Session ${sid || 'none'} · ${chat.selectedSessionState.kind}${tokens}`)
      return
    }
    case 'usage':
      await router.push({ path: '/settings/diagnostics', query: { view: 'usage' } })
      return
    case 'queue':
      await chat.refreshExecutionStatus(sid || '')
      pageRef.value?.querySelector<HTMLElement>('[data-queued-messages]')?.focus()
      return
    case 'schedules':
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'schedules' }))
        return
      }
      schedulesOpen.value = true
      return
    case 'team':
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'team' }))
        return
      }
      teamOpen.value = true
      return
    case 'dirs': {
      if (!sid) {
        toasts.push('error', t('chat.toasts.sessionRequiredForCommand', { command: 'dirs' }))
        return
      }
      if (bot.isBot.value || !sessionDirectory.value) {
        toasts.push('error', t('chat.errors.sessionWorkspaceInvalid'))
        return
      }
      const parsed = parseDirsSlashArgs(args)
      if (parsed.kind === 'invalid') {
        toasts.push('error', `Usage: ${commandUsage(command)}`)
        return
      }
      if (parsed.kind === 'list') {
        workingDirectoriesRevision.value += 1
        workingDirectoriesOpen.value = true
        return
      }
      if (parsed.kind === 'add') {
        const result = await registerSessionWorkingDirectory(sid, parsed.path, parsed.access)
        workingDirectoriesRevision.value += 1
        workingDirectoriesOpen.value = true
        const accessLabel = String(
          t(
            result.access === 'readonly'
              ? 'chat.workingDirectories.accessReadonly'
              : result.access === 'readwrite'
                ? 'chat.workingDirectories.accessReadwrite'
                : 'chat.workingDirectories.accessInherit',
          ),
        )
        if (result.added) {
          toasts.push(
            'success',
            String(t('chat.workingDirectories.added', { path: result.directory, access: accessLabel })),
          )
        } else if (result.updated) {
          toasts.push(
            'success',
            String(t('chat.workingDirectories.updated', { path: result.directory, access: accessLabel })),
          )
        } else {
          toasts.push('info', String(t('chat.workingDirectories.alreadyCovered', { path: result.directory })))
        }
        return
      }
      const removed = await removeSessionWorkingDirectory(sid, parsed.path)
      workingDirectoriesRevision.value += 1
      workingDirectoriesOpen.value = true
      if (removed.removed) {
        toasts.push('success', String(t('chat.workingDirectories.removed', { path: removed.directory })))
      } else {
        toasts.push('info', String(t('chat.workingDirectories.notMounted', { path: removed.directory })))
      }
      return
    }
    case 'background':
      await chat.selectSession(null)
      return
    case 'inline-ui': {
      const reference = args.trim()
      const candidates = Array.from(pageRef.value?.querySelectorAll<HTMLElement>('[data-inline-embed]') || [])
      const target = reference
        ? candidates.find((node) => node.dataset.inlineReference === reference)
        : candidates.at(-1)
      if (!target) toasts.push('info', String(t('inlineUi.referenceUnavailable')))
      else {
        target.scrollIntoView({
          block: 'center',
          behavior: window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 'auto' : 'smooth',
        })
        target
          .querySelector<HTMLElement>('button, input, select, summary, [tabindex="0"]')
          ?.focus({ preventScroll: true })
      }
      return
    }
    case 'plan':
      if (!sid) toasts.push('info', String(t('chat.planViewer.requiresSession')))
      else openPlanViewer()
      return
  }
}

function showPluginCommandFeedback(result: PluginCommandResult) {
  const message = [result.title, result.summary].filter((value) => String(value || '').trim()).join(': ')
  if (result.status === 'succeeded') {
    toasts.push('success', message || 'Plugin operation completed')
  } else if (result.status === 'failed') {
    toasts.push('error', result.detail?.trim() || message || 'Plugin operation failed')
  } else {
    toasts.push('info', result.detail?.trim() || message || `Plugin operation ${result.status}`)
  }
  for (const diagnostic of result.diagnostics || []) {
    const path = diagnostic.path ? `${diagnostic.path}: ` : ''
    const detail = `${path}${diagnostic.message}`.trim()
    if (detail) toasts.push(result.status === 'failed' ? 'error' : 'info', detail)
  }
}

async function applyPluginCommandResult(
  result: PluginCommandResult,
  promptMode: 'submit' | 'return',
): Promise<string | null> {
  showPluginCommandFeedback(result)
  let returnedPrompt: string | null = null
  for (const effect of result.effects || []) {
    if (effect.kind === 'insert_prompt') {
      const prompt = effect.prompt.trim()
      if (!prompt) continue
      if (promptMode === 'return') returnedPrompt = prompt
      else await submitPromptFromCommand(prompt)
      continue
    }
    if (effect.kind === 'navigate') {
      if (!effect.path.startsWith('/')) throw new Error(t('chat.errors.pluginNavigationMustBeRelative'))
      await router.push(effect.path)
      continue
    }
    if (effect.kind === 'open_url') {
      const url = new URL(effect.url, window.location.href)
      if (url.protocol !== 'http:' && url.protocol !== 'https:') {
        throw new Error(t('chat.errors.pluginUrlMustBeHttp'))
      }
      window.open(url.toString(), '_blank', 'noopener,noreferrer')
    }
  }
  return returnedPrompt
}

async function handleCommandSelected(command: Exclude<Command, { kind: 'external' }>) {
  try {
    if (command.kind === 'builtin') {
      await executeBuiltInCommand(command)
      return
    }
    const result = await chatCommands.runPluginSlashCommand(`/${command.name}`, commandSessionId() || '')
    if (result) await applyPluginCommandResult(result, 'submit')
  } catch (err) {
    toasts.push('error', err instanceof Error ? err.message : String(err))
  }
}

async function send() {
  await submitComposer('send')
}

async function submitComposer(mode: 'send' | 'steer' = 'send') {
  if (!bot.canSendConversation()) return
  if (acpSessionStatus.isReadOnly.value) {
    toasts.push(
      'info',
      String(
        t(
          acpSessionStatus.readOnlyReason.value === 'mirrored_subagent'
            ? 'chat.nativeAgent.readOnlySubagent'
            : 'chat.nativeAgent.readOnlyHistory',
        ),
      ),
    )
    return
  }
  if (failedDraftSlot.peek()) {
    toasts.push('info', String(t('chat.attachments.recoverBeforeSend')))
    return
  }
  if (sending.value) return
  const sid = chat.selectedSessionId
  const generation = attachmentGeneration()
  const errors = preparationErrorCount()
  sending.value = true
  try {
    await waitForAttachments()
    if (!bot.canSendConversation() || chat.selectedSessionId !== sid || attachmentGeneration() !== generation) return
    if (preparationErrorCount() !== errors) {
      toasts.push('info', String(t('chat.attachments.preparationFailed')))
      return
    }
    try {
      await sendReady(sid, mode)
    } catch (error) {
      toasts.push('error', error instanceof Error ? error.message : String(error))
    }
  } finally {
    sending.value = false
  }
}

async function sendReady(sid: string | null, mode: 'send' | 'steer' = 'send') {
  let text = draft.value.trim()
  const filesSnapshot = attachedFiles.value.slice()
  const draftSnapshot = draft.value
  const segmentsSnapshot: ComposerSegment[] = composerRef.value?.getSegments?.() ?? [
    { type: 'text', text: draftSnapshot },
    ...filesSnapshot.map((file) => ({ type: 'attachment' as const, id: file.id })),
  ]
  let outgoingSegments = segmentsSnapshot

  // The editor document is what reaches the provider, so derive the outgoing
  // body text from that same source instead of trusting the draft string alone.
  // A send must never drop the text the user sees while still posting the
  // attachments; the two sources drifting apart is what produced a text message
  // plus a second, later attachment message in the transcript.
  const segmentText = segmentsSnapshot
    .filter((part): part is { type: 'text'; text: string } => part.type === 'text')
    .map((part) => part.text)
    .join('')
  if (!text) text = segmentText.trim()
  if ((!sid && filesSnapshot.length > 0) || (!text && filesSnapshot.length === 0)) return

  if (
    mode === 'send' &&
    text &&
    filesSnapshot.length === 0 &&
    !(externalAgentLabel.value && isExternalAgentCommandInvocation(text))
  ) {
    try {
      await chatCommands.ensureLocalCommands()
      if (!bot.canSendConversation() || chat.selectedSessionId !== sid) return
      const matchedCommand = matchSlashCommand(commands.value, text)
      const externalPlanCommand =
        externalAgentLabel.value &&
        matchedCommand?.command.kind === 'builtin' &&
        matchedCommand.command.action === 'plan' &&
        matchedCommand.args.trim()
          ? commands.value.find(
              (candidate) => candidate.kind === 'external' && candidate.name.toLowerCase() === 'agent:plan',
            )
          : null
      if (externalPlanCommand) {
        const qualified = `/${externalPlanCommand.name} ${matchedCommand!.args.trim()}`
        text = qualified
        outgoingSegments = [{ type: 'text', text: qualified }]
      } else if (matchedCommand?.command.kind === 'builtin') {
        draft.value = ''
        closeCommandPalette()
        await executeBuiltInCommand(matchedCommand.command, matchedCommand.args)
        return
      } else if (matchedCommand?.command.kind === 'external' && externalAgentLabel.value) {
        const qualified = `/${matchedCommand.command.name}${matchedCommand.args ? ` ${matchedCommand.args}` : ''}`
        text = qualified
        outgoingSegments = [{ type: 'text', text: qualified }]
      } else if (externalAgentLabel.value && parseSlashInvocation(text)?.name === 'compact') {
        const parsed = parseSlashInvocation(text)!
        const qualified = `/agent:compact${parsed.args ? ` ${parsed.args}` : ''}`
        text = qualified
        outgoingSegments = [{ type: 'text', text: qualified }]
      } else {
        const result = await chatCommands.runPluginSlashCommand(text, sid || '')
        if (result) {
          const prompt = await applyPluginCommandResult(result, 'return')
          if (prompt) {
            text = prompt
            outgoingSegments = [{ type: 'text', text: prompt }]
          } else {
            draft.value = ''
            closeCommandPalette()
            return
          }
        }
      }
    } catch (err) {
      toasts.push('error', err instanceof Error ? err.message : String(err))
      return
    }
  }

  if (!bot.canSendConversation() || !sid || chat.selectedSessionId !== sid) return

  if (
    mode === 'send' &&
    !externalAgentLabel.value &&
    (!modelSelection.selectedProviderId.value || !modelSelection.selectedModelId.value)
  ) {
    toasts.push('error', t('chat.toasts.selectModelBeforeSending'))
    return
  }

  const runCfg =
    mode === 'steer' || externalAgentLabel.value
      ? {}
      : deriveSendRunConfig({
          selectedProviderId: modelSelection.selectedProviderId.value,
          selectedAdapterId: modelSelection.selectedAdapterId.value,
          selectedModelId: modelSelection.selectedModelId.value,
          selectedThinkingMode: modelSelection.selectedThinkingMode.value,
          selectedSpeedMode: modelSelection.selectedSpeedMode.value,
          modelSource: modelSelection.modelSource.value,
          thinkingModeSource: modelSelection.thinkingModeSource.value,
          speedModeSource: modelSelection.speedModeSource.value,
        })

  // UX: if the editor is expanded, collapse it on send.
  if (editorFullscreen.value && !editorClosing.value) {
    closeEditorFullscreen()
  }

  // The editor document is what reaches the provider, so derive the submitted
  // body from it: one text part with a placeholder per inline attachment, plus the
  // attachments as their own parts.
  const messageSegments: ComposerSegment[] =
    outgoingSegments.some((part) => part.type === 'text' && part.text.trim()) || !text
      ? outgoingSegments
      : [{ type: 'text', text }, ...outgoingSegments]
  const composed = composeOutgoingText(
    messageSegments,
    filesSnapshot,
    String(t('chat.messageItem.fileFallback')).trim(),
  )

  // Remove only the submitted draft and files. A newer edit or attachment
  // staged while this send was preparing belongs to the next message.
  if (draft.value === draftSnapshot) draft.value = ''
  const sentFileIds = new Set(filesSnapshot.map((file) => file.id))
  for (const file of filesSnapshot) if (file.url) submittingAttachmentUrls.add(file.url)
  composerRef.value?.removeAttachmentNodes?.([...sentFileIds])
  attachedFiles.value = attachedFiles.value.filter((file) => !sentFileIds.has(file.id))
  commandOpen.value = false
  commandQuery.value = ''
  await nextTick()
  scrollToBottom('smooth')
  try {
    const readyAttachments = new Map<string, JsonValue>()
    const workspace = filesSnapshot.some(
      (file) => file.composerKind !== 'skill_ref' && !file.composerNode && !file.url && !!file.serverPath,
    )
      ? await chat.resolveSessionWorkspace(sid)
      : null
    const filesById = new Map(filesSnapshot.map((file) => [file.id, file]))
    for (const id of composed.attachmentIds) {
      const f = filesById.get(id)
      if (!f || readyAttachments.has(id)) continue
      if (f.composerNode) {
        readyAttachments.set(id, syncResourceComposerNode(f, f.composerNode))
        continue
      }
      let path = ''
      let sha256: string | undefined
      let size = Number.isFinite(f.size) && f.size > 0 ? Math.floor(f.size) : undefined
      const dataUrl = typeof f.url === 'string' ? f.url.trim() : ''
      if (dataUrl) {
        const dataBase64 = f.blob ? undefined : attachmentBase64(dataUrl)
        const uploaded = await chat.uploadWorkspaceAttachment(sid, {
          filename: f.filename,
          dataBase64,
          ...(f.blob ? { blob: f.blob } : {}),
          mime: f.mime,
        })
        path = String(uploaded.path || '').trim()
        sha256 = uploaded.sha256
        size = Number.isFinite(uploaded.size_bytes) ? Math.max(0, Math.floor(uploaded.size_bytes)) : size
      } else if (f.serverPath && workspace) {
        path = workspaceRelativePath(f.serverPath, workspace.path)
      }
      if (!path) throw new Error(`Attachment could not be prepared: ${f.filename}`)
      readyAttachments.set(
        id,
        resourceComposerNode({
          path,
          filename: f.filename,
          mime: f.mime,
          size,
          sha256,
          delivery: f.delivery || 'reference',
        }),
      )
    }

    if (!bot.canSendConversation() || chat.selectedSessionId !== sid) {
      throw new DOMException('Conversation changed before sending', 'AbortError')
    }
    const parts: JsonValue[] = []
    if (externalAgentLabel.value) {
      // ACP prompts preserve the position of each reference among text blocks.
      for (const segment of messageSegments) {
        if (segment.type === 'text') {
          if (segment.text) parts.push(segment)
        } else {
          const node = readyAttachments.get(segment.id)
          if (node) parts.push(node)
          readyAttachments.delete(segment.id)
        }
      }
    } else if (composed.typedText) {
      parts.push({ type: 'text', text: composed.text })
    }
    parts.push(...readyAttachments.values())
    if (mode === 'steer') {
      await chat.steerMessage(sid, parts)
    } else {
      await chat.sendMessage(sid, { ...runCfg, parts })
    }
    if (mode === 'send' && externalAgentLabel.value && isExternalAgentCompactCommand(text, true)) {
      const targetSid = sid
      acpCompactSubmitting.value = true
      void waitForSessionCompaction(targetSid, {
        shouldContinue: () => chat.selectedSessionId === targetSid,
      })
        .then(async (settled) => {
          if (chat.selectedSessionId !== targetSid) return
          await Promise.allSettled([
            chat.refreshMessages(targetSid, { silent: true }),
            chat.refreshExecutionStatus(targetSid, true),
            acpSessionStatus.refresh(),
          ])
          if (!settled.ok && settled.reason !== 'cancelled') {
            toasts.push('error', String(t('chat.cacheGuard.compactionFailedAborted')))
          }
        })
        .finally(() => {
          acpCompactSubmitting.value = false
        })
    }

    // Match the TUI: only a successfully submitted plain-text draft enters
    // global prompt history. Messages containing resources/attachments are
    // intentionally excluded because recalling them would silently lose data.
    if (filesSnapshot.length === 0) recordPromptHistory(text)
  } catch (e) {
    // Restore composer content on failure.
    if (
      chat.selectedSessionId === sid &&
      !draft.value &&
      attachedFiles.value.length === 0 &&
      pendingAttachments.value.length === 0
    ) {
      draft.value = draftSnapshot
      attachedFiles.value = filesSnapshot
      await nextTick()
      composerRef.value?.restoreSegments?.(segmentsSnapshot)
    } else {
      failedDraftSlot.save({ sessionId: sid, text: draftSnapshot, files: filesSnapshot, segments: segmentsSnapshot })
      failedDraftVersion.value++
      toasts.push('error', String(t('chat.attachments.failedDraftSaved')))
    }
    throw e
  } finally {
    submittingAttachmentUrls.clear()
    attachments.releaseUnusedAttachmentUrls()
  }
}

const lastMessageKey = computed(() => {
  const last = chat.messages[chat.messages.length - 1]
  if (!last) return ''
  const lastPart = last.parts[last.parts.length - 1]
  const part = (lastPart || {}) as { text?: string; content?: string }
  const textLen =
    typeof part.text === 'string'
      ? String(part.text).length
      : typeof part.content === 'string'
        ? String(part.content).length
        : 0
  return `${last.info.id}:${last.parts.length}:${lastPart?.id || ''}:${textLen}`
})

watch(
  () => lastMessageKey.value,
  () => {
    // Preserve user scroll position if they intentionally scrolled up.
    if (pendingInitialScrollSessionId.value) return
    scheduleScrollToBottom()
  },
)

const lastHandledSessionActionSeq = ref(0)

watch(
  // Session actions can be requested from the ChatSidebar while ChatPage
  // is unmounted (mobile session switcher). Make the watcher immediate so a
  // pending request is handled on mount.
  () => [ui.sessionActionSeq, isFocusedWorkspacePane.value, chat.selectedSessionId] as const,
  ([seq, focused, sid]) => {
    if (!seq) return
    if (seq === lastHandledSessionActionSeq.value) return
    const actionId = ui.sessionActionId
    if (!actionId) return
    if (!focused || (ui.sessionActionSessionId && ui.sessionActionSessionId !== sid)) return
    if (workspacePane && ui.sessionActionWindowId && ui.sessionActionWindowId !== workspacePane.windowId.value) return
    lastHandledSessionActionSeq.value = seq
    handleSessionActionRequest(actionId)
    ui.clearSessionActionRequest()
  },
  { immediate: true, flush: 'post' },
)

let pageDisposed = false
onBeforeUnmount(() => {
  pageDisposed = true
})
onMounted(async () => {
  await transcriptPreferences.refresh()
  if (pageDisposed) return
  // MainLayout already refreshes these, but keep Chat resilient on direct navigation.
  if (!isAcp.value && !chat.sessions.length) await chat.refreshSessions().catch(() => {})

  if (pageDisposed) return
  const sid = (chat.selectedSessionId || '').trim()
  if (sid && !pendingInitialScrollSessionId.value) {
    requestInitialScroll(sid)
  }

  if (!isAcp.value) {
    await modelSelection.loadProvidersAndModels()
    if (pageDisposed) return
    modelSelection.applySessionSelection()
    await loadCommands()
    if (pageDisposed) return
  }
  navIndex.value = Math.max(0, navigableMessageIds.value.length - 1)

  commandPointerHandler = (event: MouseEvent | TouchEvent) => {
    const target = event.target as Node | null
    if (!target) return

    // Keep menus open when interacting within them.
    if (composerPickerRef.value?.containsTarget?.(target)) return
    if (composerControlsRef.value && composerControlsRef.value.contains(target)) return
    if (target instanceof Element && target.closest('[data-command-palette="true"]')) return
    if (target instanceof Element && target.closest('[data-prompt-history-palette="true"]')) return

    // Clicking anywhere else closes picker panels.
    closeComposerPickerMenu()

    // Don't dismiss command suggestions while the user is still interacting
    // with the textarea.
    const textarea = getComposerInput(composerRef.value)
    if (textarea && textarea.contains(target)) return
    closePromptHistory()
    closeCommandPalette()
  }
  document.addEventListener('pointerdown', commandPointerHandler, true)

  chatStopShortcutHandler = (event: KeyboardEvent) => {
    if (!isFocusedWorkspacePane.value || event.repeat || !isStopRunShortcut(event) || isImeComposing(event)) return
    event.preventDefault()
    if (!canAbort.value) return
    void abortRun()
  }
  window.addEventListener('keydown', chatStopShortcutHandler, true)

  chatFocusInHandler = (event: FocusEvent) => {
    const target = event.target as Node | null
    if (!target || !pageRef.value?.contains(target)) return
    const element = target instanceof Element ? target : target.parentElement
    if (!element) return

    if (element.closest('[data-chat-input="true"]')) {
      ui.setGlobalSelection('chat-input', String(chat.selectedSessionId || 'composer').trim() || 'composer', {
        ...paneWindowScope(),
        meta: { source: 'chat-composer-focus' },
      })
      return
    }

    const messageId = resolveMessageIdFromTarget(element)
    if (messageId) {
      ui.setGlobalSelection('chat-message', messageId, {
        ...paneWindowScope(),
        meta: { source: 'chat-message-focus' },
      })
    }
  }

  chatPointerUpHandler = (event: PointerEvent) => {
    const target = event.target as Node | null
    if (!target || !pageRef.value?.contains(target)) return

    const messageId = resolveMessageIdFromTarget(target)
    if (messageId) {
      ui.setGlobalSelection('chat-message', messageId, {
        ...paneWindowScope(),
        meta: { source: 'chat-message-pointerup' },
      })
    }

    if (hasTextSelection()) {
      const sid = String(chat.selectedSessionId || '').trim()
      const token = sid ? `${sid}:${Date.now()}` : `selection:${Date.now()}`
      ui.setGlobalSelection('chat-text', token, {
        ...paneWindowScope(),
        meta: {
          source: 'chat-text-selection',
          ...(messageId ? { messageId } : {}),
        },
      })
    }
  }

  document.addEventListener('focusin', chatFocusInHandler, true)
  document.addEventListener('pointerup', chatPointerUpHandler, true)
})

watch(
  () => sessionDirectory.value,
  () => {
    if (isAcp.value) return
    void loadCommands()
    void modelSelection.loadProvidersAndModels()
  },
)

// Template is rendered by ./chat/ChatPageView.vue. Keep this file under 1000 LOC by
// passing a context bag (refs + handlers) to the view.
const viewCtx = {
  // Stores / environment.
  chat,
  ui,

  // Template refs.
  pageRef,
  scrollEl,
  contentEl,
  bottomEl,
  composerBarRef,
  composerRef,
  composerControlsRef,
  composerPickerRef,
  modelTriggerRef,
  profileTriggerRef,
  thinkingTriggerRef,
  speedTriggerRef,

  // Composer + attachments.
  failedAttachmentDraft,
  restoreFailedAttachmentDraft,
  discardFailedAttachmentDraft,
  draft,
  attachedFiles,
  pendingAttachments,
  attachmentsBusy,
  attachmentsPanelOpen,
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
  commands: filteredCommands,
  commandsLoading: chatCommands.commandsLoading,
  commandIcon: chatCommands.commandIcon,
  openCommandPalette,
  selectCommand,
  setCommandQuery,
  promptHistoryOpen,
  promptHistoryQuery,
  promptHistoryEntries: filteredPromptHistoryEntries,
  promptHistoryIndex,
  promptHistoryAutoFocus: promptHistoryOpen,
  handleFileInputChange,
  removeAttachment,
  skillCatalog: composerSkills,
  skillCatalogLoading,
  loadSkillCatalog,
  attachSkill,
  clearAttachments,
  openFilePicker,
  openProjectAttachDialog,
  toggleAttachmentsPanel,
  setAttachmentsPanelOpen,
  closeAttachmentsPanel,
  composerFullscreenActive,
  composerSplitTopCollapsed,
  composerTargetHeight,
  composerMaxHeight,
  handleComposerResize,
  resetComposerHeight,
  toggleEditorFullscreen,

  // Header.
  isBot: bot.isBot,
  botName: bot.name,
  botAvatar: bot.avatar,
  openBotEditor,
  openBotProjects,
  fillBotSuggestion: (text: string) => {
    if (!bot.ownsConversation()) return
    draft.value = draft.value.trim() ? `${draft.value}\n\n${text}` : text
    void nextTick(() => getComposerInput(composerRef.value)?.focus())
  },
  canFillExternalAgentSuggestion,
  fillExternalAgentSuggestion,
  externalAgentSuggestions,
  acpIsReadOnly: acpSessionStatus.isReadOnly,
  acpReadOnlyReason: acpSessionStatus.readOnlyReason,
  acpParentSessionId: acpSessionStatus.parentSessionId,
  acpCanForkSession: acpSessionStatus.canFork,
  acpForkBusy,
  forkAcpSession,
  navigateToSession,
  acpSupportsDirectories: acpSessionStatus.supportsDirectories,
  acpAdditionalDirectories: acpSessionStatus.additionalDirectories,
  acpDirectoriesSaving: acpSessionStatus.directoriesSaving,
  updateAcpDirectories: updateAcpDirectoriesGuarded,
  refreshAcpStatus: acpSessionStatus.refresh,
  acpSupportsSystemPrompt: acpSessionStatus.supportsSystemPrompt,
  guardAcpOptionChange,
  canCompactSession,
  compactingSession,
  handleCompactCurrentSession,
  canForkMessage,
  canRevertMessage,
  revertInPlaceOnly,
  sessionEnded,
  canAbort,
  abortRun,

  // Messages.
  renderBlocks,
  pendingInitialScrollSessionId,
  loadingOlder,
  showTimestamps,
  formatTime,
  copiedMessageId,
  revertBusyMessageId,
  isStreamingAssistantMessage,
  showRunLoading,
  currentPhase,
  handleForkFromMessage,
  handleRevertFromMessage: handleRevertFromMessageGuarded,
  handleCopyMessage,

  // Activity rendering.
  activityInitiallyExpandedForPart,
  activityCollapseSignal,
  isActivityExpanded,
  setActivityExpanded,
  isReasoningPart,
  isMetaPart,
  transcriptPartExpanded,
  setTranscriptPartExpanded,
  loadFoldedActivity,
  setTranscriptPartPageSize,

  // TUI-parity transcript navigation and search.
  transcriptSearchInputRef,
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

  // Scroll + nav.
  handleScroll,
  handleWheel,
  loadOlderHistory: loadOlderAndPreserveViewport,
  preparePartReveal: () => {
    enterAnchoredReading()
  },
  isAtBottom,
  navigableMessageIds,
  navBottomOffset,
  navIndex,
  navTotal,
  navTotalLabel,
  navCurrentOrdinal,
  navPrev,
  navNext,
  navToMessage,
  scrollToBottom,

  // Model, thinking mode, and speed mode selection.
  externalAgentLabel,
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
  ...modelSelection,
  composerStatusExtra,
  composerBottomRightStatus,
  schedulesOpen,
  teamOpen,
  workingDirectoriesOpen,
  workingDirectoriesRevision,
  agentParentId,
  returnFromSide,
  sideParentId,
  planViewer,
  planViewerOpen,
  planVisible,

  // Send/stop.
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
  canSteerActiveRun,
  steerActiveRun,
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
} satisfies ChatPageViewContext

onBeforeUnmount(() => {
  acpRecoveryController?.abort()
  acpRecoveryController = null
  // Transcript data is owned by the application-level chat store, not by a
  // single pane.  A workspace split can unmount/recreate one ChatPage while
  // the other pane is still alive; clearing the shared cache here would make
  // the next focus change fetch the same transcript again and discard data
  // the user already loaded.  The store is intentionally kept until the app
  // lifecycle ends (or an explicit cache reset is requested).
  if (commandPointerHandler) {
    document.removeEventListener('pointerdown', commandPointerHandler, true)
    commandPointerHandler = null
  }
  if (chatStopShortcutHandler) {
    window.removeEventListener('keydown', chatStopShortcutHandler, true)
    chatStopShortcutHandler = null
  }
  if (chatFocusInHandler) {
    document.removeEventListener('focusin', chatFocusInHandler, true)
    chatFocusInHandler = null
  }
  if (chatPointerUpHandler) {
    document.removeEventListener('pointerup', chatPointerUpHandler, true)
    chatPointerUpHandler = null
  }
})
</script>

<template>
  <div class="flex h-full min-h-0 flex-col">
    <AcpWelcome
      v-if="
        isAcp &&
        (!isAcpSessionId(chat.selectedSessionId) ||
          acpViewRecovering ||
          acpViewHydrating ||
          acpViewError ||
          !chat.selectedSession)
      "
      :loading="acpViewRecovering || acpViewHydrating"
      :error="
        acpViewRecovering || acpViewHydrating
          ? ''
          : acpViewError ||
            (acpViewLoaded && isAcpSessionId(chat.selectedSessionId) && !chat.selectedSession
              ? String(t('chat.nativeAgent.viewExpired'))
              : '')
      "
      @open-sidebar="openAcpSidebar"
    />
    <ChatPageView v-else-if="bot.ready.value" :ctx="viewCtx" />
    <section
      v-else
      class="flex h-full flex-col items-center justify-center gap-4 px-6 text-center"
      :aria-busy="bot.loading.value"
      data-testid="bot-loading"
    >
      <div class="flex h-12 w-12 items-center justify-center rounded-2xl bg-primary/10 text-primary" aria-hidden="true">
        <span class="text-xl">✦</span>
      </div>
      <h1 class="text-lg font-semibold">{{ t('bot.title') }}</h1>
      <p v-if="!bot.error.value" role="status" aria-live="polite" class="text-sm text-muted-foreground">
        {{ t('bot.loading') }}
      </p>
      <div v-else role="alert" class="max-w-sm space-y-3">
        <p class="text-sm font-medium">{{ t('bot.loadFailed') }}</p>
        <p class="break-words text-xs text-muted-foreground">{{ bot.error.value }}</p>
        <button
          type="button"
          class="min-h-11 rounded-lg bg-primary px-5 text-sm text-primary-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2"
          @click="retryBotConversation"
        >
          {{ t('common.retry') }}
        </button>
      </div>
      <button
        type="button"
        class="min-h-11 rounded-lg px-4 text-sm text-muted-foreground hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
        @click="openBotProjects"
      >
        {{ t('bot.projects') }}
      </button>
    </section>
  </div>
</template>
