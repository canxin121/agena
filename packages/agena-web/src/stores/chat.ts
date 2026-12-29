import { isAcpSessionId } from '@/lib/acpSession'
import { normalizeMessageIdentity } from '@/lib/messageIdentity'
import { resourceComposerNode } from '@/lib/composerAttachments'
import type { McpAppMedia, McpAppMessageContent } from '@/features/mcpApps/media'
import { MAX_ATTACHMENTS } from '@/pages/chat/attachmentIngestion'
import { defineStore } from 'pinia'
import { useUiStore } from './ui'
import { useBtwStore } from './btw'
import { computed, onScopeDispose, ref } from 'vue'

import * as chatApi from './chat/api'
import { sessionRoutingScope, sessionWasDeleted } from './chat/sessionMutationSync'
import { TranscriptCacheIndex } from './chat/transcriptCache'
import { normalizeAgenaPart } from './chat/api'
import {
  binarySearchById,
  compareChatIds,
  mergeMessageInfo,
  mergePartSnapshot,
  upsertMessageEntryIn,
  upsertPart,
} from './chat/messageIndex'
import { createSessionRunConfigPersister, loadSessionRunConfigMap } from './chat/runConfig'
import { ApiError } from '../lib/api'
import { createRevalidator } from '../lib/revalidation'
import { createLatestRequestGuard } from '../lib/latestRequest'
import { isDocumentVisible } from '../lib/backgroundReads'
import { connectSessionLive } from '../lib/sessionLive'
import {
  applyResourceEvent,
  canReuseResource,
  captureResourceObservation,
  checkResourceVersions,
  invalidateResources,
  subscribeResource,
} from '../lib/resourceSync'
import { isRunInFlight, isRunTerminal } from '../lib/chatRunState'
import {
  interactiveRequests,
  pendingPartInteractions,
  type InteractiveRequest,
  type InteractiveRequestKind,
} from '../lib/interactiveRequests'
import { setLocalJson, getLocalJson } from '../lib/persist'
import { readLastSessionId, writeLastSessionId, clearLastSessionId } from '../lib/lastSession'
import { localStorageKeys } from '../lib/persistence/storageKeys'
import { useToastsStore } from './toasts'
import { useDirectoryStoreUnscoped } from './directory'
import { i18n } from '../i18n'
import { normalizeSessionState, sessionStateIsBusy, sessionStateRequests } from '../types/chat'
import type { SseEvent } from '../lib/sse'
import type {
  AttentionEvent,
  MessageEntry,
  MessageFold,
  MessageInfo,
  MessagePart,
  Session,
  SessionRunConfig,
  SessionState,
  SessionUsage,
} from '../types/chat'
import type { JsonObject, JsonValue } from '../types/json'
import { readSessionIdFromQuery } from '@/app/navigation/sessionQuery'
import { useWorkspacePaneContext, type WorkspacePaneContext } from '@/app/workspace/workspacePaneContext'
import { DEFAULT_TRANSCRIPT_PART_PAGE_SIZE, normalizeTranscriptPartPageSize } from '@/pages/chat/transcriptPartPaging'
import { reconcileTranscriptFolds, transcriptFoldKey } from './chat/transcriptFolds'
import { isQueueOnlyMessage } from '@/pages/chat/conversationMessages'

// ─── constants ──────────────────────────────────────────────────────────────

const SESSION_PAGE_SIZE = 30
// Keep session entry cheap: one transcript page is two messages, so opening a
// session always shows a user message and the AI reply that answers it. A
// message is one role group of runs (an assistant reply can continue over
// several runs), and the server never splits a group at a page boundary, so a
// page is never only half of one reply. Older pages use the same size.
const MESSAGE_PAGE_SIZE = 2
const OLDER_MESSAGE_PAGE_SIZE = 2
const MAX_STAGED_MCP_APP_MEDIA_BYTES = 32 * 1024 * 1024
type StagedMcpAppContext = McpAppMessageContent & { scope: number; sending: boolean }

function isRecord(value: JsonValue): value is JsonObject {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

function asRecord(value: JsonValue): JsonObject {
  return isRecord(value) ? value : {}
}

function readString(value: JsonValue): string {
  return typeof value === 'string' ? value.trim() : ''
}

function readNumber(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) ? value : undefined
}

function loadStoredTranscriptPartPageSize(): number {
  return normalizeTranscriptPartPageSize(
    getLocalJson<unknown>(localStorageKeys.chat.transcriptPartPageSize, DEFAULT_TRANSCRIPT_PART_PAGE_SIZE),
  )
}

type SessionHydrationOptions = { windowId?: string | null; isCurrent?: () => boolean }

/** Server creation instant of a session, in epoch milliseconds, when known. */
function sessionCreatedMs(session: Session | null | undefined): number | null {
  const createdAt = typeof session?.created_at === 'string' ? session.created_at.trim() : ''
  const value = createdAt ? Date.parse(createdAt) : Number.NaN
  return Number.isFinite(value) && value > 0 ? value : null
}

const useChatStoreDefinition = defineStore('chat', () => {
  const toasts = useToastsStore()
  // A store is created once for the whole app, so this must be the raw store:
  // a pane-scoped view captured here would bind every consumer to that pane's
  // window scope.
  const directoryStore = useDirectoryStoreUnscoped()

  // ─── sessions ─────────────────────────────────────────────────────────────
  const sessions = ref<Session[]>([])
  const sessionsById = ref<Record<string, Session>>({})
  const sessionDirectoryBySessionId = ref<Record<string, string>>({})
  const sessionsLoading = ref(false)
  const sessionsError = ref<string | null>(null)

  // ─── selected session ─────────────────────────────────────────────────────
  const selectedSessionId = ref<string | null>(loadStoredSelectedSession())
  const messagesBySession = ref<Record<string, MessageEntry[]>>({})
  const transcriptCache = new TranscriptCacheIndex()
  const evictedTranscriptSessions = new Set<string>()
  let cacheEvictionTimer: ReturnType<typeof setTimeout> | undefined
  function scheduleTranscriptEviction() {
    if (cacheEvictionTimer !== undefined) return
    cacheEvictionTimer = setTimeout(() => {
      cacheEvictionTimer = undefined
      const protectedIds = new Set([...visibleSessions.keys(), ...refreshMessagesInFlightBySession.keys()])
      if (selectedSessionId.value) protectedIds.add(selectedSessionId.value)
      for (const sid of transcriptCache.evictions(protectedIds)) {
        transcriptCache.remove(sid)
        evictedTranscriptSessions.add(sid)
        delete messagesBySession.value[sid]
        clearMessagesHydrated(sid)
        delete historyCursorBySession.value[sid]
        delete historyExhaustedBySession.value[sid]
        delete historyLimitBySession.value[sid]
        delete historyOlderLoadedBySession.value[sid]
        transcriptObservations.delete(sid)
        transcriptRecovery.delete(sid)
        membershipRevalidation.delete(sid)
        messageRevalidators.get(sid)?.dispose()
        messageRevalidators.delete(sid)
        clearMessageRefreshRetry(sid)
      }
    }, 1000)
  }
  const messagesHydratedBySession = ref<Record<string, boolean>>({})
  const messages = computed<MessageEntry[]>(() => {
    const sid = selectedSessionId.value
    if (!sid) return []
    const list = messagesBySession.value[sid]
    return Array.isArray(list) ? list : []
  })
  const messagesLoading = ref(false)
  const messagesError = ref<string | null>(null)

  // Number of older parts revealed by one explicit user action. The initial
  // visible tail is intentionally fixed at five and does not change when this
  // input changes.
  const transcriptPartPageSize = ref(loadStoredTranscriptPartPageSize())

  const historyLimitBySession = ref<Record<string, number>>({})
  const historyUserMessageCountBySession = ref<Record<string, number | null>>({})
  const historyLoadingBySession = ref<Record<string, boolean>>({})
  const foldLoadingByKey = ref<Record<string, boolean>>({})
  const foldErrorByKey = ref<Record<string, string>>({})
  const historyErrorBySession = ref<Record<string, string>>({})
  const historyExhaustedBySession = ref<Record<string, boolean>>({})
  const historyCursorBySession = ref<Record<string, string | null>>({})
  // Do not infer this from the number of MessageEntry objects: an older raw
  // page may belong entirely to an already-loaded, folded assistant reply and
  // therefore add parts without adding another message entry.
  const historyOlderLoadedBySession = ref<Record<string, boolean>>({})

  const composerDraftBySession = ref<Record<string, string>>({})

  const attentionBySession = ref<Record<string, AttentionEvent>>({})
  // Only a full execution snapshot enumerates all pending requests. List and
  // metadata resources may carry the same version with a compact state.
  const interactiveBySession = ref<Record<string, { version: number; requests: InteractiveRequest[] }>>({})
  const interactionDrafts = ref<
    Record<
      string,
      Record<
        string,
        {
          selected: string[][]
          customDrafts: string[]
          customOpen: boolean[]
          questionPage: number
          busy: boolean
        }
      >
    >
  >({})
  function getInteractionDraft(sessionId: string, requestId: string) {
    const drafts = (interactionDrafts.value[sessionId] ??= {})
    return (drafts[requestId] ??= { selected: [], customDrafts: [], customOpen: [], questionPage: 0, busy: false })
  }
  const sessionRunConfigBySession = ref<Record<string, SessionRunConfig>>({})
  const sessionUsageBySession = ref<Record<string, SessionUsage>>({})
  // Keep the server execution projection separate from the compact run
  // config.  The composer status line needs agent and permission
  // fields that are not part of the model picker configuration.
  const sessionExecutionBySession = ref<Record<string, NonNullable<chatApi.AgenaExecutionState['execution']>>>({})
  sessionRunConfigBySession.value = loadSessionRunConfigMap(localStorageKeys.chat.sessionRunConfig)
  const runConfigPersister = createSessionRunConfigPersister(
    localStorageKeys.chat.sessionRunConfig,
    () => Object.fromEntries(Object.entries(sessionRunConfigBySession.value).filter(([id]) => !isAcpSessionId(id))),
  )

  // ─── timers / inflight guards ─────────────────────────────────────────────
  let refreshSessionsInFlight: Promise<void> | null = null
  const getSessionInFlightById = new Map<string, Promise<Session>>()
  const refreshMessagesRetryTimerBySession = new Map<string, number>()
  const refreshMessagesFailuresBySession = new Map<string, number>()
  const refreshMessagesRequestSeqBySession = new Map<string, number>()
  const refreshMessagesInFlightBySession = new Map<string, Promise<void>>()
  const refreshExecutionInFlightBySession = new Map<string, Promise<void>>()
  const deletedSessions = new Set<string>()
  const removedParts = new Map<string, Set<string>>()
  const membershipRevalidation = new Set<string>()
  const transcriptRecovery = new Set<string>()
  const transcriptObservations = new Map<string, ReturnType<typeof captureResourceObservation>>()
  const executionRecovery = new Set<string>()
  const executionObservations = new Map<string, ReturnType<typeof captureResourceObservation>>()
  const executionWriteEpoch = new Map<string, number>()
  const executionControlVersions = new Map<string, number>()
  const sessionRecoveryResources = () =>
    [...visibleSessions.keys()].flatMap((sid) => [`session:${sid}:state`, `session:${sid}:parts`])
  const visibleSessions = new Map<string, number>()
  const sessionResourceSubscriptions = new Map<string, () => void>()
  const messageRevalidators = new Map<string, ReturnType<typeof createRevalidator>>()
  const statusRevalidators = new Map<string, ReturnType<typeof createRevalidator>>()
  const sessionsRevalidator = createRevalidator(
    async () => {
      await refreshSessionsInFlight?.catch(() => {})
      await refreshSessions()
    },
    { intervalMs: 250, retryMs: 5000, enabled: isDocumentVisible },
  )
  const releaseSessionsResource = subscribeResource('sessions', (event) => {
    // Live metadata/deletions are applied to the cache below; visible session
    // state has its own subscription. The global bootstrap list is needed
    // only to recover a change discovered by the shared revision check.
    if (event?.type !== 'session_changed') sessionsRevalidator.invalidate(150)
  })

  function messageRevalidator(sid: string) {
    let queue = messageRevalidators.get(sid)
    if (!queue) {
      queue = createRevalidator(
        async () => {
          await refreshMessagesInFlightBySession.get(sid)
          if (transcriptRecovery.has(sid)) {
            const key = `session:${sid}:parts`
            const observed = transcriptObservations.get(sid)
            if (observed?.token) await checkResourceVersions(sessionRecoveryResources())
            if (
              observed?.scope === captureResourceObservation(key).scope &&
              observed.token &&
              canReuseResource(key, observed.token)
            ) {
              membershipRevalidation.delete(sid)
              return
            }
          }
          await refreshMessages(sid, { silent: true })
        },
        { intervalMs: 250, enabled: () => isDocumentVisible() && isSessionVisible(sid) },
      )
      messageRevalidators.set(sid, queue)
    }
    return queue
  }

  function retainSession(sid: string) {
    transcriptCache.touch(sid)
    visibleSessions.set(sid, (visibleSessions.get(sid) || 0) + 1)
    if (!sessionResourceSubscriptions.has(sid)) {
      const releaseState = subscribeResource(
        `session:${sid}:state`,
        (event) => {
          if (event?.type === 'runtime_signal' && event.properties?.kind === 'activity') return
          scheduleSessionStatusRefresh(sid)
        },
        {
          onInvalidate: (reason) => {
            if (reason === 'mutation') {
              void refreshExecutionStatus(sid, true).catch(() => scheduleSessionStatusRefresh(sid))
            }
          },
        },
      )
      const releaseTranscript = subscribeResource(`session:${sid}:parts`, (event) => {
        if (event?.type === 'session_changed') return
        transcriptRecovery.add(sid)
        membershipRevalidation.add(sid)
        messageRevalidator(sid).invalidate(0)
      })
      const releaseLive = connectSessionLive(
        sid,
        (event) => {
          applyResourceEvent(event)
          applyEvent(event)
        },
        () => {
          transcriptRecovery.add(sid)
          executionRecovery.add(sid)
          membershipRevalidation.add(sid)
          invalidateResources([`session:${sid}:parts`, `session:${sid}:state`])
          messageRevalidator(sid).invalidate(0)
          scheduleSessionStatusRefresh(sid, 0)
        },
      )
      sessionResourceSubscriptions.set(sid, () => {
        releaseLive()
        releaseState()
        releaseTranscript()
      })
    }
    statusRevalidators.get(sid)?.resume()
    messageRevalidators.get(sid)?.resume()
    // Changes can advance the shared revision index while this session has
    // no mounted subscriber. Reopening it must compare its retained body,
    // even when the next heartbeat repeats an already-known token.
    executionRecovery.add(sid)
    invalidateResources([`session:${sid}:state`])
    scheduleSessionStatusRefresh(sid, 0)
    if (evictedTranscriptSessions.delete(sid)) void refreshMessages(sid, { silent: true }).catch(() => {})
    let released = false
    return () => {
      if (released) return
      released = true
      const count = (visibleSessions.get(sid) || 1) - 1
      if (count) visibleSessions.set(sid, count)
      else {
        visibleSessions.delete(sid)
        sessionResourceSubscriptions.get(sid)?.()
        sessionResourceSubscriptions.delete(sid)
        statusRevalidators.get(sid)?.pause()
        messageRevalidators.get(sid)?.pause()
        scheduleTranscriptEviction()
      }
    }
  }

  function isSessionVisible(sid: string) {
    return visibleSessions.has(sid)
  }

  function reconcileLiveState() {
    // A reconnect racing the initial unversioned bootstrap read needs one
    // trailing list. Settled snapshots recover through the shared tokens.
    if (refreshSessionsInFlight) sessionsRevalidator.invalidate(0)
    // Cached inactive conversations are revalidated when opened again.
    for (const sid of Object.keys(messagesBySession.value)) membershipRevalidation.add(sid)
    for (const sid of new Set([...visibleSessions.keys(), selectedSessionId.value].filter(Boolean) as string[])) {
      transcriptRecovery.add(sid)
      executionRecovery.add(sid)
      invalidateResources([`session:${sid}:parts`, `session:${sid}:state`])
      messageRevalidator(sid).invalidate(0)
      scheduleSessionStatusRefresh(sid, 0)
    }
  }
  const presentedInteractiveRequestBySession = new Map<string, string>()
  // Incremented when an explicit transcript cache reset happens. In-flight
  // requests capture this generation so a late response cannot repopulate a
  // cache that has already been reset.
  let transcriptCacheGeneration = 0
  const mcpAppContexts = new Map<string, Map<string, StagedMcpAppContext>>()
  const mcpAppContextRevision = ref(0)
  let createSessionInFlight: Promise<Session | null> | null = null
  const workspaceRequestById = new Map<number, Promise<{ id: number; path: string } | null>>()
  const directoryHydrationOwners = new Map<string, object>()
  const lastSessionErrorToastByKey = new Map<string, { at: number; message: string }>()

  function loadStoredSelectedSession(): string | null {
    return readLastSessionId() || null
  }

  // The client remembers the conversation it used last, independently of any
  // selection being cleared: opening Files or closing a tab must not erase the
  // conversation that the session-scoped settings pages edit.
  function persistSelectedSession(id: string | null) {
    if (id) writeLastSessionId(id)
  }

  function pushErrorToastWithDedupe(key: string, message: string, timeoutMs = 4500, dedupeWindowMs = 1200) {
    const dedupeKey = (key || '').trim() || '__global__'
    const msg = (message || '').trim()
    if (!msg) return
    const now = Date.now()
    const prev = lastSessionErrorToastByKey.get(dedupeKey)
    if (prev && prev.message === msg && now - prev.at < Math.max(0, Math.floor(dedupeWindowMs))) return
    lastSessionErrorToastByKey.set(dedupeKey, { at: now, message: msg })
    toasts.push('error', msg, timeoutMs)
  }

  // ─── session list ─────────────────────────────────────────────────────────

  function sessionMetadataSnapshot<T extends Partial<Session> & { id: string }>(incoming: T): T {
    const sid = incoming.id
    const current = sessionsById.value[sid]
    if (!current?.state || !incoming.state || !executionControlVersions.has(sid)) return incoming
    // Lists carry metadata versions, not execution control versions. Retain
    // the last ordered execution snapshot and treat this row as a hint to
    // reconcile it. Inactive sessions retain the invalidation until opened.
    executionRecovery.add(sid)
    invalidateResources([`session:${sid}:state`])
    scheduleSessionStatusRefresh(sid, 0)
    return { ...incoming, state: current.state }
  }

  function indexSessions(list: Session[]) {
    const nextById = sessionsById.value
    for (const s of list) {
      const sid = typeof s?.id === 'string' ? s.id.trim() : ''
      if (sid && !isAcpSessionId(sid) && !deletedSessions.has(sid) && !(Number(nextById[sid]?.version || 0) > Number(s.version || 0)))
        nextById[sid] = sessionMetadataSnapshot(s)
    }
    sessionsById.value = nextById
  }

  function upsertSessionCache(
    updated: (Partial<Session> & { id: string }) | null | undefined,
    executionSnapshot = false,
    recent: 'promote' | 'existing' | 'none' = 'promote',
  ) {
    if (!updated || typeof updated !== 'object') return
    const sid = typeof updated.id === 'string' ? updated.id.trim() : ''
    if (!sid || deletedSessions.has(sid)) return
    if (updated.version !== undefined && Number(sessionsById.value[sid]?.version || 0) > updated.version) return
    if (!executionSnapshot) updated = sessionMetadataSnapshot(updated)
    const merged = { ...(sessionsById.value[sid] || {}), ...updated, id: sid } as Session
    sessionsById.value[sid] = merged
    if (isAcpSessionId(sid) || recent === 'none') return
    const hasInCurrent = sessions.value.some((s) => s.id === sid)
    if (hasInCurrent) {
      sessions.value = sessions.value.map((s) => (s.id === sid ? { ...s, ...merged } : s))
    } else if (recent === 'promote') {
      sessions.value = [{ ...merged }, ...sessions.value].slice(0, SESSION_PAGE_SIZE)
    }
  }

  function scheduleSessionsRefresh(delayMs = 250) {
    sessionsRevalidator.invalidate(delayMs)
  }

  function getSessionById(sessionId: string | null | undefined): Session | null {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    return sessionsById.value[sid] ?? sessions.value.find((s) => s.id === sid) ?? null
  }

  /** Creation time of the open session; session-scoped model caches compare against it. */
  const selectedSessionCreatedMs = computed(() => sessionCreatedMs(getSessionById(selectedSessionId.value)))

  async function refreshSessionsInternal() {
    sessionsLoading.value = true
    sessionsError.value = null
    try {
      const page = await chatApi.listSessions({ limit: SESSION_PAGE_SIZE, excludeSubagents: true })
      const list = Array.isArray(page?.sessions) ? page.sessions : []
      indexSessions(list)
      sessions.value = list.filter((s) => !deletedSessions.has(s.id)).map((s) => sessionsById.value[s.id] || s)
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      const authRequired = err instanceof ApiError && err.status === 401 && (err.code || '').trim() === 'auth.required'
      sessionsError.value = null
      if (!authRequired) {
        pushErrorToastWithDedupe('sessions', msg || 'Failed to load sessions', 4500, 12_000)
        throw err
      }
    } finally {
      sessionsLoading.value = false
    }
  }

  async function refreshSessions() {
    if (refreshSessionsInFlight) return refreshSessionsInFlight
    const request = refreshSessionsInternal()
    refreshSessionsInFlight = request
    try {
      await request
    } finally {
      if (refreshSessionsInFlight === request) refreshSessionsInFlight = null
    }
  }

  const selectedSession = computed(() => getSessionById(selectedSessionId.value))

  const selectedSessionState = computed<SessionState>(() => {
    const state = selectedSession.value?.state
    return state || { kind: 'ready', data: {} }
  })

  const selectedSessionDirectory = computed<string | null>(() => {
    const sid = selectedSessionId.value
    if (!sid) return null
    return sessionDirectoryBySessionId.value[sid] || null
  })

  async function workspaceForSession(session: Session): Promise<{ id: number; path: string } | null> {
    const sessionId = String(session.id || '').trim()
    const workspaceId = Number(session.workspace_id)
    if (!sessionId || !Number.isSafeInteger(workspaceId) || workspaceId <= 0) return null

    let request = workspaceRequestById.get(workspaceId)
    if (!request) {
      request = chatApi
        .getWorkspace(workspaceId)
        .then((workspace) => workspace)
        .catch(() => null)
        .finally(() => workspaceRequestById.delete(workspaceId))
      workspaceRequestById.set(workspaceId, request)
    }
    const workspace = await request
    if (!workspace?.path) return null
    sessionDirectoryBySessionId.value = {
      ...sessionDirectoryBySessionId.value,
      [sessionId]: workspace.path,
    }
    return workspace
  }

  async function hydrateSessionDirectory(
    session: Session,
    windowId?: string | null,
    isCurrent?: () => boolean,
  ): Promise<void> {
    const workspace = await workspaceForSession(session)
    if (!workspace || isCurrent?.() === false) return
    const targetWindowId = String(windowId || '').trim()
    if (targetWindowId) {
      directoryStore.setDirectoryForWindow(targetWindowId, workspace.path)
      return
    }
    if (selectedSessionId.value === session.id) directoryStore.setDirectory(workspace.path)
  }

  async function hydrateSession(id: string | null, opts?: SessionHydrationOptions) {
    const sid = String(id || '').trim()
    if (!sid) return
    // Opening a conversation in any pane — split windows, non-focused panes,
    // bot bindings — is what "used last" means; the selection ref only follows
    // the focused pane, so the record cannot live only there.
    if (opts?.isCurrent?.() !== false) writeLastSessionId(sid)
    const windowId = String(opts?.windowId || '').trim()
    const owner = {}
    if (windowId) directoryHydrationOwners.set(windowId, owner)
    const isCurrent = () =>
      (!windowId || directoryHydrationOwners.get(windowId) === owner) && opts?.isCurrent?.() !== false

    let session = getSessionById(sid)
    if (!session) {
      let request = getSessionInFlightById.get(sid)
      if (!request) {
        request = chatApi.getSession(sid).finally(() => {
          if (getSessionInFlightById.get(sid) === request) getSessionInFlightById.delete(sid)
        })
        getSessionInFlightById.set(sid, request)
      }
      session = await request
      upsertSessionCache(session)
    }
    void hydrateSessionDirectory(session, windowId, isCurrent).finally(() => {
      if (windowId && directoryHydrationOwners.get(windowId) === owner) directoryHydrationOwners.delete(windowId)
    })

    if (!Array.isArray(messagesBySession.value[sid])) {
      messagesBySession.value = { ...messagesBySession.value, [sid]: [] }
    }

    if (!messagesHydratedBySession.value[sid]) {
      await refreshMessages(sid)
    }
    // A cached transcript does not imply a current execution/queue snapshot.
    void refreshExecutionStatus(sid).catch(() => scheduleSessionStatusRefresh(sid))
  }

  // ─── selection ────────────────────────────────────────────────────────────

  /**
   * Select one session and hydrate it. `opts.windowId` targets the pane the
   * selection came from, so a window-scoped view hydrates its own state.
   */
  async function selectSession(id: string | null, opts?: { windowId?: string | null }) {
    const sid = (id || '').trim()
    const windowId = String(opts?.windowId || '').trim()
    if (!sid && windowId) directoryHydrationOwners.delete(windowId)
    selectedSessionId.value = sid || null
    persistSelectedSession(sid || null)
    messagesError.value = null
    messagesLoading.value = false

    if (!sid) return
    await hydrateSession(sid, opts)
  }

  // ─── messages ─────────────────────────────────────────────────────────────

  function sessionMessageLimit(sessionId: string): number {
    void sessionId
    return MESSAGE_PAGE_SIZE
  }

  function ensureSessionMessages(sessionId: string): MessageEntry[] {
    const sid = (sessionId || '').trim()
    if (!sid) return []
    const existing = messagesBySession.value[sid]
    if (Array.isArray(existing)) return existing
    messagesBySession.value = { ...messagesBySession.value, [sid]: [] }
    return messagesBySession.value[sid] as MessageEntry[]
  }

  function setSessionMessages(sessionId: string, list: MessageEntry[]) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (deletedSessions.has(sid)) return
    const removed = removedParts.get(sid)
    if (removed?.size)
      list = list
        .filter((entry) => !removed.has(entry.info.id))
        .map((entry) => ({
          ...entry,
          parts: entry.parts.filter((part) => !removed.has(part.id)),
        }))
    const existing = messagesBySession.value[sid]
    transcriptCache.set(
      sid,
      list.flatMap(
        (entry): Array<[string, unknown]> => [
          [entry.info.id, entry.info],
          ...entry.parts.map((part): [string, unknown] => [part.id, part]),
        ],
      ),
    )
    scheduleTranscriptEviction()
    if (Array.isArray(existing)) {
      existing.splice(0, existing.length, ...list)
      return
    }
    messagesBySession.value = { ...messagesBySession.value, [sid]: list }
  }

  function markMessagesHydrated(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (messagesHydratedBySession.value[sid]) return
    messagesHydratedBySession.value = { ...messagesHydratedBySession.value, [sid]: true }
  }

  function clearMessagesHydrated(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (!Object.prototype.hasOwnProperty.call(messagesHydratedBySession.value, sid)) return
    const next = { ...messagesHydratedBySession.value }
    delete next[sid]
    messagesHydratedBySession.value = next
  }

  function normalizeMessageList(list: MessageEntry[]): MessageEntry[] {
    return [...list].sort((a, b) => compareChatIds(String(a?.info?.id ?? ''), String(b?.info?.id ?? '')))
  }

  function mergeMessageLists(
    older: MessageEntry[],
    newer: MessageEntry[],
    opts?: { authoritativeFolds?: boolean; preferCachedOnTie?: boolean },
  ): MessageEntry[] {
    const partOwners = new Map<string, { messageId: string; anchored: boolean }>()
    for (const m of [...older, ...newer]) {
      const id = String(m?.info?.id ?? '')
      if (!id) continue
      for (const p of m.parts || []) {
        const pid = String(p?.id ?? '')
        if (!pid) continue
        const anchored = id !== pid
        const prev = partOwners.get(pid)
        if (!prev || (anchored && !prev.anchored)) {
          partOwners.set(pid, { messageId: id, anchored })
        }
      }
    }
    const map = new Map<string, MessageEntry>()
    for (const m of [...older, ...newer]) {
      const id = String(m?.info?.id ?? '')
      if (!id) continue
      const filteredParts = (m.parts || []).filter((p) => {
        const pid = String(p?.id ?? '')
        if (!pid) return true
        const owner = partOwners.get(pid)
        return !owner || owner.messageId === id
      })
      if (filteredParts.length === 0 && (m.parts?.length ?? 0) > 0 && !map.has(id)) continue
      const candidate: MessageEntry =
        filteredParts.length === (m.parts?.length ?? 0) ? m : { ...m, parts: filteredParts }
      const existing = map.get(id)
      if (existing) {
        const merged: MessageEntry = {
          info: mergeMessageInfo(existing.info, candidate.info, { preferCachedOnTie: opts?.preferCachedOnTie }),
          parts: [...existing.parts],
          ...(existing.folds || candidate.folds ? { folds: [...(existing.folds || [])] } : {}),
        }
        const partMap = new Map<string, MessagePart>()
        for (const p of [...merged.parts, ...(candidate.parts || [])]) {
          const pid = String(p?.id ?? '')
          // Equal revisions may add a previously omitted detail section.
          // Keep cached identities when the factual snapshot is unchanged.
          if (pid)
            partMap.set(
              pid,
              partMap.has(pid)
                ? mergePartSnapshot(partMap.get(pid)!, p, { preferCachedOnTie: opts?.preferCachedOnTie })
                : p,
            )
        }
        merged.parts = [...partMap.values()].sort((a, b) => compareChatIds(String(a.id), String(b.id)))
        // A fold-free second message can be the result of a local expansion,
        // while a second message with folds is an authoritative transcript
        // refresh. Prefer the second message's fold snapshot when present;
        // otherwise retain the currently active local fold until the explicit
        // expansion request updates it.
        const preferredFolds = opts?.authoritativeFolds
          ? candidate.folds || []
          : candidate.folds?.length
            ? candidate.folds
            : existing.folds || []
        const foldMap = new Map<string, MessageFold>()
        for (const fold of preferredFolds) {
          const key = String(fold.runId)
          const previous = foldMap.get(key)
          const normalized = {
            ...fold,
            hiddenCount: Math.max(0, Math.floor(Number(fold.hiddenCount))),
          }
          if (!previous || normalized.hiddenCount <= previous.hiddenCount) foldMap.set(key, normalized)
        }
        const activeFolds = [...foldMap.values()].filter((fold) => fold.hiddenCount > 0 && Boolean(fold.nextCursor))
        if (activeFolds.length) merged.folds = activeFolds
        else delete merged.folds
        map.set(id, merged)
      } else {
        map.set(id, candidate)
      }
    }
    return normalizeMessageList([...map.values()])
  }

  function nextRefreshMessagesRequestSeq(sessionId: string): number {
    const sid = (sessionId || '').trim()
    if (!sid) return 0
    const next = (refreshMessagesRequestSeqBySession.get(sid) || 0) + 1
    refreshMessagesRequestSeqBySession.set(sid, next)
    return next
  }

  function isLatestRefreshMessagesRequest(
    sessionId: string,
    requestSeq: number,
    generation = transcriptCacheGeneration,
  ): boolean {
    const sid = (sessionId || '').trim()
    if (!sid || requestSeq <= 0) return false
    return (
      !deletedSessions.has(sid) &&
      generation === transcriptCacheGeneration &&
      refreshMessagesRequestSeqBySession.get(sid) === requestSeq
    )
  }

  function clearMessageRefreshRetry(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    refreshMessagesFailuresBySession.delete(sid)
    const timer = refreshMessagesRetryTimerBySession.get(sid)
    if (typeof timer === 'number') {
      window.clearTimeout(timer)
      refreshMessagesRetryTimerBySession.delete(sid)
    }
  }

  function scheduleMessageRefreshRetry(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (refreshMessagesRetryTimerBySession.has(sid)) return
    const failures = Math.min(7, (refreshMessagesFailuresBySession.get(sid) || 0) + 1)
    refreshMessagesFailuresBySession.set(sid, failures)
    const delay = Math.min(30_000, 500 * 2 ** (failures - 1))
    const timer = window.setTimeout(() => {
      refreshMessagesRetryTimerBySession.delete(sid)
      if ((selectedSessionId.value !== sid && !isSessionVisible(sid)) || !isDocumentVisible())
        return
      void refreshMessages(sid, { silent: true }).catch(() => {})
    }, delay)
    refreshMessagesRetryTimerBySession.set(sid, timer)
  }

  function resumeMessageRefresh() {
    if (document.visibilityState === 'hidden') return
    sessionsRevalidator.resume()
    for (const sid of visibleSessions.keys()) {
      messageRevalidators.get(sid)?.resume()
      statusRevalidators.get(sid)?.resume()
    }
    for (const sid of refreshMessagesFailuresBySession.keys()) {
      if ((isSessionVisible(sid) || selectedSessionId.value === sid) && !refreshMessagesRetryTimerBySession.has(sid))
        void refreshMessages(sid, { silent: true }).catch(() => {})
    }
  }
  if (typeof document !== 'undefined') document.addEventListener?.('visibilitychange', resumeMessageRefresh)
  onScopeDispose(() => {
    clearTimeout(cacheEvictionTimer)
    transcriptCache.clear()
    if (typeof document !== 'undefined') document.removeEventListener?.('visibilitychange', resumeMessageRefresh)
    for (const timer of refreshMessagesRetryTimerBySession.values()) window.clearTimeout(timer)
    refreshMessagesRetryTimerBySession.clear()
    sessionsRevalidator.dispose()
    releaseSessionsResource()
    for (const release of sessionResourceSubscriptions.values()) release()
    for (const queue of messageRevalidators.values()) queue.dispose()
    for (const queue of statusRevalidators.values()) queue.dispose()
  })

  function upsertSessionRunConfig(sessionId: string, patch: Partial<SessionRunConfig>) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    const now = Date.now()
    const prev = sessionRunConfigBySession.value[sid] || { at: 0 }
    const next: SessionRunConfig = {
      ...prev,
      ...patch,
      at: Math.max(prev.at || 0, now),
    }
    sessionRunConfigBySession.value = { ...sessionRunConfigBySession.value, [sid]: next }
    runConfigPersister.persistSoon()
  }

  function extractRunConfigFromMessageInfo(info: MessageInfo | null | undefined): Partial<SessionRunConfig> {
    if (!info) return {}
    const out: Partial<SessionRunConfig> = {}
    const providerID = readString(info.providerID as JsonValue)
    const modelID = readString(info.modelID as JsonValue)
    const adapterID = readString(info.adapterID as JsonValue)
    if (providerID) out.providerID = providerID
    if (adapterID) out.adapterID = adapterID
    if (modelID) out.modelID = modelID
    return out
  }

  async function refreshMessagesInternal(
    sessionId: string,
    opts?: { silent?: boolean; replace?: boolean; authoritativeFolds?: boolean },
  ): Promise<void> {
    const sid = (sessionId || '').trim()
    if (!sid) return

    const requestSeq = nextRefreshMessagesRequestSeq(sid)
    const generation = transcriptCacheGeneration
    const isSelected = selectedSessionId.value === sid
    const hasCache = (messagesBySession.value[sid]?.length ?? 0) > 0
    const silent = Boolean(opts?.silent)

    if (!silent && isSelected && !hasCache) messagesLoading.value = true
    if (isSelected) messagesError.value = null

    try {
      if (membershipRevalidation.delete(sid)) {
        try {
          const loaded = ensureSessionMessages(sid)
          const ids = loaded.flatMap((entry) => [entry.info.id, ...entry.parts.map((part) => part.id)])
          const current = await chatApi.getLoadedParts(sid, [...new Set(ids)])
          if (!isLatestRefreshMessagesRequest(sid, requestSeq, generation)) return
          const present = new Set(current.map((part) => String(part.part_id)))
          let removed = removedParts.get(sid)
          if (!removed) removedParts.set(sid, (removed = new Set()))
          for (const id of ids) if (!present.has(id)) removed.add(id)
          const entries = chatApi.entriesFromParts(
            sid,
            current,
            [],
            loaded.map((entry) => Number(entry.info.id)),
          )
          setSessionMessages(sid, mergeMessageLists(ensureSessionMessages(sid), entries, { preferCachedOnTie: true }))
        } catch (error) {
          membershipRevalidation.add(sid)
          throw error
        }
      }
      // A reconcile/recovery/visibility resume asks for a fresh transcript even
      // when the parts resource never moved. Replacing every message then only
      // churns object identity and re-renders the whole list, so keep the
      // rendered cache while its own parts revision is still current. Explicit
      // replace callers, an empty cache and a failed probe still rebuild.
      if (!opts?.replace && hasCache && messagesHydratedBySession.value[sid]) {
        const transcriptKey = `session:${sid}:parts`
        const observed = transcriptObservations.get(sid)
        const observedToken = observed?.token
        if (observed?.scope === captureResourceObservation(transcriptKey).scope && observedToken) {
          const reusable = await checkResourceVersions([transcriptKey])
            .then(() => canReuseResource(transcriptKey, observedToken))
            .catch(() => false)
          if (!isLatestRefreshMessagesRequest(sid, requestSeq, generation)) return
          if (reusable) return
        }
      }
      const limit = sessionMessageLimit(sid)
      const page = await chatApi.listMessages(sid, limit, undefined, DEFAULT_TRANSCRIPT_PART_PAGE_SIZE, true)
      if (!isLatestRefreshMessagesRequest(sid, requestSeq, generation)) return
      clearMessageRefreshRetry(sid)
      const ordered = normalizeMessageList(page.entries)
      const hasLoadedOlder = historyOlderLoadedBySession.value[sid] === true
      const currentMessages = ensureSessionMessages(sid)
      const shouldReplace = opts?.replace === true
      // A refresh can race with SSE delivery. Merge a live cache into the
      // server page so a valid part received during the request is not
      // discarded just because it was not in that page's snapshot. Explicit
      // rewind/replace callers still get exact server replacement semantics.
      const nextMessages =
        shouldReplace || (!currentMessages.length && !hasLoadedOlder)
          ? ordered
          : reconcileTranscriptFolds(
              mergeMessageLists(currentMessages, ordered, {
                authoritativeFolds: opts?.authoritativeFolds,
                preferCachedOnTie: true,
              }),
              ordered,
              currentMessages,
            )
      setSessionMessages(sid, nextMessages)
      // A queued input can start before polling sees the preceding reply end.
      // That reply has then left the recent window, but its cached spinner and
      // open content still need the backend's final facts.
      const windowIds = new Set(ordered.map((entry) => entry.info.id))
      const retiredReplyIds = (shouldReplace ? [] : currentMessages)
        .filter(
          (entry) =>
            entry.info.role === 'assistant' &&
            isRunInFlight(entry.info.runState || entry.info.finish) &&
            !windowIds.has(entry.info.id),
        )
        .flatMap((entry) => [
          entry.info.id,
          ...entry.parts.filter((part) => isRunInFlight(part.partState)).map((part) => part.id),
        ])
      await reconcileLoadedParts(sid, retiredReplyIds)
      if (!isLatestRefreshMessagesRequest(sid, requestSeq, generation)) return
      if (!messagesHydratedBySession.value[sid]) delete historyErrorBySession.value[sid]
      markMessagesHydrated(sid)
      if (page.observation && page.observation.scope === captureResourceObservation(`session:${sid}:parts`).scope)
        transcriptObservations.set(sid, page.observation)
      historyUserMessageCountBySession.value = {
        ...historyUserMessageCountBySession.value,
        [sid]: page.userMessageCount,
      }
      historyLimitBySession.value = { ...historyLimitBySession.value, [sid]: nextMessages.length }
      if (!hasLoadedOlder) {
        historyCursorBySession.value = { ...historyCursorBySession.value, [sid]: page.nextCursor ?? null }
        historyExhaustedBySession.value = { ...historyExhaustedBySession.value, [sid]: page.hasMore !== true }
      }

      // Capture run config from the last message that carries provider/model.
      for (let i = nextMessages.length - 1; i >= 0; i -= 1) {
        const patch = extractRunConfigFromMessageInfo(nextMessages[i]?.info)
        if (patch.providerID || patch.modelID) {
          upsertSessionRunConfig(sid, patch)
          break
        }
      }

      // Rehydrate status + attention after load.
      void refreshExecutionStatus(sid).catch(() => scheduleSessionStatusRefresh(sid))
    } catch (err) {
      if (!isLatestRefreshMessagesRequest(sid, requestSeq, generation)) return
      const msg = err instanceof Error ? err.message : String(err)
      if (!messagesHydratedBySession.value[sid]) historyErrorBySession.value[sid] = msg
      const authRequired = err instanceof ApiError && err.status === 401 && (err.code || '').trim() === 'auth.required'
      if (selectedSessionId.value === sid) {
        messagesError.value = null
        if (authRequired) {
          clearMessageRefreshRetry(sid)
        } else {
          pushErrorToastWithDedupe(`messages:${sid}`, msg || 'Failed to load messages', silent ? 3500 : 4500, 8000)
        }
      }
      // `hasCache` was captured before the request. SSE may have populated the
      // cache while the request was in flight, so inspect the current cache
      // before clearing anything. Never turn a transient refresh failure into
      // a visible empty conversation.
      const hasCurrentCache = (messagesBySession.value[sid]?.length ?? 0) > 0
      if (!authRequired && !(err instanceof ApiError && err.status === 404)) {
        scheduleMessageRefreshRetry(sid)
      }
      if (err instanceof ApiError && err.status === 404) forgetSession(sid)
      if (!hasCurrentCache && !silent) {
        setSessionMessages(sid, [])
      }
    } finally {
      if (generation === transcriptCacheGeneration && !silent && selectedSessionId.value === sid)
        messagesLoading.value = false
    }
  }

  async function refreshMessages(
    sessionId: string,
    opts?: { silent?: boolean; replace?: boolean; authoritativeFolds?: boolean },
  ) {
    const sid = (sessionId || '').trim()
    if (!sid) return

    const existing = refreshMessagesInFlightBySession.get(sid)
    if (existing) {
      await existing
      return
    }

    const request = refreshMessagesInternal(sid, opts)
    refreshMessagesInFlightBySession.set(sid, request)
    try {
      await request
    } finally {
      if (refreshMessagesInFlightBySession.get(sid) === request) {
        refreshMessagesInFlightBySession.delete(sid)
      }
    }
  }

  const selectedHistory = computed(() => {
    const sid = selectedSessionId.value
    if (!sid) return { loading: false, exhausted: false, limit: 0 }
    return {
      loading: Boolean(historyLoadingBySession.value[sid]),
      exhausted: Boolean(historyExhaustedBySession.value[sid]),
      limit: typeof historyLimitBySession.value[sid] === 'number' ? Number(historyLimitBySession.value[sid]) : 0,
      userMessageCount:
        typeof historyUserMessageCountBySession.value[sid] === 'number'
          ? Number(historyUserMessageCountBySession.value[sid])
          : null,
    }
  })

  async function loadOlderMessages(sessionId: string, options?: chatApi.ListMessagesOptions) {
    const sid = (sessionId || '').trim()
    if (!sid) return false

    // A scroll event can arrive while the initial recent-page request is
    // still pending.  Let that request establish the cursor first; otherwise
    // both calls would fetch the same first page with a null cursor.
    const initialRequest = refreshMessagesInFlightBySession.get(sid)
    if (initialRequest) await initialRequest

    if (historyLoadingBySession.value[sid]) return false
    if (historyExhaustedBySession.value[sid]) return false

    const generation = transcriptCacheGeneration

    historyLoadingBySession.value = { ...historyLoadingBySession.value, [sid]: true }
    historyErrorBySession.value = { ...historyErrorBySession.value, [sid]: '' }
    try {
      const cursor = historyCursorBySession.value[sid] ?? null
      const page = await chatApi.listMessages(
        sid,
        OLDER_MESSAGE_PAGE_SIZE,
        cursor,
        DEFAULT_TRANSCRIPT_PART_PAGE_SIZE,
        false,
        options,
      )
      if (generation !== transcriptCacheGeneration) return false
      if (page.hasMore && (!page.nextCursor || page.nextCursor === cursor)) {
        throw new Error(i18n.global.t('chat.errors.historyPaginationStalled'))
      }
      const normalized = normalizeMessageList(page.entries)
      const merged = mergeMessageLists(normalized, ensureSessionMessages(sid))
      setSessionMessages(sid, merged)
      historyUserMessageCountBySession.value = {
        ...historyUserMessageCountBySession.value,
        [sid]: page.userMessageCount,
      }
      historyLimitBySession.value = { ...historyLimitBySession.value, [sid]: merged.length }
      historyOlderLoadedBySession.value = { ...historyOlderLoadedBySession.value, [sid]: true }
      historyCursorBySession.value = { ...historyCursorBySession.value, [sid]: page.nextCursor ?? null }
      historyExhaustedBySession.value = { ...historyExhaustedBySession.value, [sid]: page.hasMore !== true }
      // Only reconcile if any newly loaded historical entry has pending interactions or queued state.
      if (needsExecutionReconcileForEntries(sid, normalized)) {
        void reconcileExecutionParts(sid).catch(() => scheduleSessionStatusRefresh(sid))
      }
      return normalized.length > 0
    } catch (error) {
      if (generation === transcriptCacheGeneration) {
        historyErrorBySession.value = {
          ...historyErrorBySession.value,
          [sid]: error instanceof Error ? error.message : String(error),
        }
      }
      return false
    } finally {
      if (generation === transcriptCacheGeneration) {
        historyLoadingBySession.value = { ...historyLoadingBySession.value, [sid]: false }
      }
    }
  }

  function applyMessageFoldReplacement(
    list: MessageEntry[],
    previous: MessageFold,
    next: MessageFold,
  ): MessageEntry[] {
    return list.map((entry) => {
      const existingFolds = entry.folds
      if (!existingFolds?.length) return entry
      const matches = existingFolds.some(
        (fold) => fold.runId === previous.runId && fold.anchorPartId === previous.anchorPartId,
      )
      if (!matches) return entry
      const folds = existingFolds
        .map((fold) => (fold.runId === previous.runId && fold.anchorPartId === previous.anchorPartId ? next : fold))
        .filter((fold) => fold.hiddenCount > 0 && Boolean(fold.nextCursor))
      if (folds.length) return { ...entry, folds }
      const { folds: _dropped, ...rest } = entry
      return rest
    })
  }

  function needsExecutionReconcileForEntries(sid: string, entries: readonly MessageEntry[]): boolean {
    const snapshot = interactiveBySession.value[sid]
    if (!snapshot || !entries.length) return false
    const queue = sessionExecutionBySession.value[sid]?.queued_messages ?? []
    const queueIds = new Set(queue.map((item) => String(item.message_id)))
    return entries.some((entry) => {
      if (entry.info.role === 'user' && entry.info.runState === 'pending' && !queueIds.has(entry.info.id)) {
        return true
      }
      return entry.parts.some((part) =>
        pendingPartInteractions(part).some(
          (request) =>
            !snapshot.requests.some(
              (pending) => pending.kind === request.kind && pending.requestId === request.requestId,
            ),
        ),
      )
    })
  }

  async function loadFoldedActivity(
    sessionId: string,
    fold: MessageFold,
    all = false,
    pageSize = transcriptPartPageSize.value,
  ): Promise<boolean> {
    const sid = (sessionId || '').trim()
    if (!sid || !fold.nextCursor || !Number.isFinite(fold.runId)) return false
    const key = transcriptFoldKey(sid, fold)
    if (foldLoadingByKey.value[key]) return false
    const generation = transcriptCacheGeneration
    foldLoadingByKey.value = { ...foldLoadingByKey.value, [key]: true }
    foldErrorByKey.value = { ...foldErrorByKey.value, [key]: '' }
    try {
      let cursor: string | null = fold.nextCursor
      let loadedAny = false
      let activeFold: MessageFold = { ...fold }
      let originalFoldAnchor: MessageFold = { ...fold }
      const seenCursors = new Set<string>()
      const requestedPageSize = all ? 1024 : normalizeTranscriptPartPageSize(pageSize)
      const loadedIds = new Set(ensureSessionMessages(sid).flatMap((entry) => entry.parts.map((part) => part.id)))
      const accumulatedEntries: MessageEntry[] = []
      let finalFoldToApply: { previous: MessageFold; next: MessageFold } | null = null

      do {
        if (seenCursors.has(cursor)) throw new Error(i18n.global.t('chat.errors.replyPaginationStalled'))
        seenCursors.add(cursor)
        const page = await chatApi.listTranscriptFoldParts(sid, activeFold.runIds, requestedPageSize, cursor)
        if (generation !== transcriptCacheGeneration) return false
        if (page.hasMore && (!page.nextCursor || page.nextCursor === cursor)) {
          throw new Error(i18n.global.t('chat.errors.replyPaginationStalled'))
        }
        const normalized = normalizeMessageList(page.entries)
        let fetchedContent = 0
        for (const entry of normalized) {
          for (const part of entry.parts) {
            if (!loadedIds.has(part.id)) {
              loadedIds.add(part.id)
              fetchedContent += 1
            }
          }
        }
        accumulatedEntries.push(...normalized)
        loadedAny = true

        // A recent snapshot can advance the reply tail while this older page
        // is in flight. Merge its content but retain that newer gap's cursor.
        const liveFold = ensureSessionMessages(sid)
          .flatMap((entry) => entry.folds || [])
          .find((item) =>
            [item.runId, ...item.runIds].some((id) => [activeFold.runId, ...activeFold.runIds].includes(id)),
          )
        if (!liveFold) {
          finalFoldToApply = null
          break
        }
        const changedCursor: boolean = liveFold.nextCursor !== originalFoldAnchor.nextCursor
        const baseFold = changedCursor ? liveFold : activeFold
        if (changedCursor) {
          originalFoldAnchor = { ...liveFold }
        }
        const remaining = Math.max(0, baseFold.hiddenCount - fetchedContent)
        cursor = changedCursor ? liveFold.nextCursor : (page.nextCursor ?? null)
        const nextAnchor = normalized.flatMap((entry) => entry.parts).at(0)?.id || baseFold.anchorPartId
        const nextFold: MessageFold = {
          ...baseFold,
          anchorPartId: changedCursor ? liveFold.anchorPartId : String(nextAnchor),
          hiddenCount: changedCursor || page.hasMore ? remaining : 0,
          nextCursor: cursor,
        }
        finalFoldToApply = { previous: originalFoldAnchor, next: nextFold }
        activeFold = nextFold
        if (!cursor || nextFold.hiddenCount <= 0 || (!all && fetchedContent > 0)) break
      } while (cursor)

      // Perform a single atomic reactive commit for all fetched pages.
      if (loadedAny && generation === transcriptCacheGeneration) {
        let merged = mergeMessageLists(accumulatedEntries, ensureSessionMessages(sid))
        if (finalFoldToApply) {
          merged = applyMessageFoldReplacement(merged, finalFoldToApply.previous, finalFoldToApply.next)
        }
        setSessionMessages(sid, merged)
        if (needsExecutionReconcileForEntries(sid, accumulatedEntries)) {
          void reconcileExecutionParts(sid).catch(() => scheduleSessionStatusRefresh(sid))
        }
      }
      return loadedAny
    } catch (error) {
      if (generation === transcriptCacheGeneration) {
        foldErrorByKey.value = {
          ...foldErrorByKey.value,
          [key]: error instanceof Error ? error.message : String(error),
        }
      }
      return false
    } finally {
      if (generation === transcriptCacheGeneration) {
        foldLoadingByKey.value = { ...foldLoadingByKey.value, [key]: false }
      }
    }
  }

  function setTranscriptPartPageSize(value: number) {
    const next = normalizeTranscriptPartPageSize(value)
    if (transcriptPartPageSize.value === next) return
    transcriptPartPageSize.value = next
    setLocalJson(localStorageKeys.chat.transcriptPartPageSize, next)
  }

  /** Drop transcript pages when the chat page is actually unmounted. */
  function clearTranscriptCache() {
    transcriptCacheGeneration += 1
    mcpAppContexts.clear()
    mcpAppContextRevision.value += 1
    transcriptObservations.clear()
    transcriptRecovery.clear()
    executionWriteEpoch.clear()
    for (const timer of refreshMessagesRetryTimerBySession.values()) window.clearTimeout(timer)
    refreshMessagesRetryTimerBySession.clear()
    refreshMessagesFailuresBySession.clear()
    refreshMessagesRequestSeqBySession.clear()
    refreshMessagesInFlightBySession.clear()
    refreshExecutionInFlightBySession.clear()
    for (const queue of messageRevalidators.values()) queue.dispose()
    messageRevalidators.clear()
    for (const queue of statusRevalidators.values()) queue.dispose()
    statusRevalidators.clear()
    // Other workspace panes may still retain a session when this pane clears
    // its transcript pages. Their subscriptions survive until release.
    for (const [sid, release] of sessionResourceSubscriptions)
      if (!isSessionVisible(sid)) {
        release()
        sessionResourceSubscriptions.delete(sid)
      }
    presentedInteractiveRequestBySession.clear()
    interactiveBySession.value = {}
    transcriptCache.clear()
    evictedTranscriptSessions.clear()
    messagesBySession.value = {}
    messagesHydratedBySession.value = {}
    historyLimitBySession.value = {}
    historyUserMessageCountBySession.value = {}
    historyLoadingBySession.value = {}
    foldLoadingByKey.value = {}
    foldErrorByKey.value = {}
    historyErrorBySession.value = {}
    historyExhaustedBySession.value = {}
    historyCursorBySession.value = {}
    historyOlderLoadedBySession.value = {}
    messagesLoading.value = false
    messagesError.value = null
  }

  // ─── execution status + attention ─────────────────────────────────────────

  function scheduleSessionStatusRefresh(sessionId: string, delayMs = 150) {
    const sid = sessionId.trim()
    if (!sid || deletedSessions.has(sid) || !isSessionVisible(sid)) return
    let queue = statusRevalidators.get(sid)
    if (!queue) {
      queue = createRevalidator(
        async () => {
          await refreshExecutionInFlightBySession.get(sid)?.catch(() => {})
          if (executionRecovery.has(sid)) {
            const key = `session:${sid}:state`
            const observed = executionObservations.get(sid)
            if (observed?.token) await checkResourceVersions(sessionRecoveryResources())
            if (
              hasInteractionSnapshot(sid) &&
              observed?.scope === captureResourceObservation(key).scope &&
              observed.token &&
              canReuseResource(key, observed.token)
            )
              return
          }
          await refreshExecutionStatus(sid)
        },
        { intervalMs: 250, retryMs: 5000, enabled: () => isDocumentVisible() && isSessionVisible(sid) },
      )
      statusRevalidators.set(sid, queue)
    }
    queue.invalidate(delayMs)
  }

  async function refreshExecutionStatusInternal(sessionId: string, forceFresh = false): Promise<void> {
    const sid = (sessionId || '').trim()
    if (!sid) return
    const key = `session:${sid}:state`
    const observed = executionObservations.get(sid)
    if (!forceFresh && observed?.scope === captureResourceObservation(key).scope && observed.token) {
      await checkResourceVersions([key])
      if (canReuseResource(key, observed.token) && hasInteractionSnapshot(sid)) {
        await reconcileExecutionParts(sid)
        return
      }
    }
    const generation = transcriptCacheGeneration
    const writeEpoch = executionWriteEpoch.get(sid) ?? 0
    const st = await chatApi.getSessionExecutionStatus(sid, forceFresh, forceFresh).catch((error) => {
      if (error instanceof ApiError && error.status === 404) {
        forgetSession(sid)
        return null
      }
      throw error
    })
    if (generation !== transcriptCacheGeneration || deletedSessions.has(sid)) return
    if (!st) throw new Error(i18n.global.t('chat.errors.statusRefreshFailed'))
    if (
      st.controlVersion === undefined &&
      writeEpoch !== (executionWriteEpoch.get(sid) ?? 0) &&
      Number(st.session.version || 0) <= Number(getSessionById(sid)?.version || 0)
    ) {
      mergeExecutionParts(sid, st.parts)
      scheduleSessionStatusRefresh(sid, 0)
      return
    }
    if (!applyExecutionStatus(st)) {
      // A newer live metadata/control event arrived while this status fetch was
      // in flight. Drop the stale body and schedule a single fresh read when
      // the snapshot is strictly behind the store's observed version.
      const cachedVersion = Number(getSessionById(sid)?.version || 0)
      const incomingVersion = Number(st.session.version || 0)
      const prevControl = executionControlVersions.get(sid)
      const staleVersion = cachedVersion > incomingVersion
      const staleControl =
        prevControl !== undefined && st.controlVersion !== undefined && st.controlVersion < prevControl
      if ((staleVersion || staleControl) && !forceFresh) {
        executionObservations.delete(sid)
        scheduleSessionStatusRefresh(sid, 120)
      }
      return
    }
    if (st.observation) executionObservations.set(sid, st.observation)
    await reconcileExecutionParts(sid)
  }

  function getPendingInteraction(sessionId: string, requestId: string, kind: InteractiveRequestKind) {
    return (
      interactiveBySession.value[sessionId]?.requests.find(
        (request) => request.requestId === requestId && request.kind === kind,
      ) ?? null
    )
  }

  function getBrowserTakeoverRequestId(sessionId: string) {
    return interactiveBySession.value[sessionId]?.requests.find(
      ({ kind, request }) =>
        kind === 'user_input' && request.source === 'host' && request.input_kind === 'browser_takeover',
    )?.requestId
  }

  function hasInteractionSnapshot(sessionId: string) {
    return Boolean(interactiveBySession.value[sessionId])
  }

  /** Reconcile queue inputs and retired asks outside the recent run window.
   * Fetch only backend-owned identities; never enumerate unloaded history. */
  async function reconcileExecutionParts(sid: string) {
    const snapshot = interactiveBySession.value[sid]
    if (!snapshot) return
    const messages = ensureSessionMessages(sid)
    const queue = sessionExecutionBySession.value[sid]?.queued_messages ?? []
    const queueIds = new Set(queue.map((item) => String(item.message_id)))
    const loadedById = new Map(messages.map((entry) => [entry.info.id, entry]))
    const ids = messages.flatMap((entry) =>
      entry.parts
        .filter((part) =>
          pendingPartInteractions(part).some(
            (request) =>
              !snapshot.requests.some(
                (pending) => pending.kind === request.kind && pending.requestId === request.requestId,
              ),
          ),
        )
        .map((part) => part.id),
    )
    for (const id of queueIds) {
      const loaded = loadedById.get(id)
      const content = asRecord(loaded?.info.runContent ?? null)
      if (!loaded || content.execution_phase !== 'queued') ids.push(id)
    }
    for (const entry of messages) {
      if (entry.info.role === 'user' && entry.info.runState === 'pending' && !queueIds.has(entry.info.id)) {
        ids.push(entry.info.id)
      }
    }
    await reconcileLoadedParts(sid, ids)
  }

  async function reconcileLoadedParts(sid: string, ids: readonly string[]) {
    if (!ids.length) return
    const generation = transcriptCacheGeneration
    const parts = await chatApi.getLoadedParts(sid, [...new Set(ids)])
    if (generation !== transcriptCacheGeneration || deletedSessions.has(sid)) return
    const present = new Set(parts.map((part) => String(part.part_id)))
    let removed = removedParts.get(sid)
    if (!removed) removedParts.set(sid, (removed = new Set()))
    let removedAny = false
    for (const id of ids) {
      if (!present.has(id) && !removed.has(id)) {
        removed.add(id)
        removedAny = true
      }
    }
    if (parts.length) {
      mergeExecutionParts(sid, parts)
    } else if (removedAny) {
      setSessionMessages(sid, ensureSessionMessages(sid))
    }
  }

  function mergeExecutionParts(sid: string, parts: chatApi.AgenaPart[] | undefined) {
    if (!parts?.length) return
    const current = ensureSessionMessages(sid)
    const entries = chatApi.entriesFromParts(
      sid,
      restrictToLoadedWindow(current, parts),
      [],
      current.map((entry) => Number(entry.info.id)),
    )
    setSessionMessages(sid, mergeMessageLists(current, entries, { preferCachedOnTie: true }))
  }

  /**
   * An execution response carries a wider recent window than the page the
   * client loaded. Its window still ends at the newest entry, so anything
   * sorting before the oldest loaded message is history the reader never
   * asked for. Merging it would insert unread messages above the viewport and
   * push the message the user just sent out of sight. Updates to known
   * identities and genuinely newer entries always pass through.
   */
  function restrictToLoadedWindow(current: MessageEntry[], parts: readonly chatApi.AgenaPart[]): chatApi.AgenaPart[] {
    if (!current.length) return [...parts]
    let floor: { id: string; runIds: Set<string> } | null = null
    for (const entry of current) {
      const msg = entry.info
      if (!floor || compareChatIds(msg.id, floor.id) < 0) {
        floor = {
          id: msg.id,
          runIds: new Set(
            [msg.id, msg.runId, ...(entry.parts || []).map((part) => part.id)]
              .filter((id): id is number | string => typeof id === 'number' || (typeof id === 'string' && id !== ''))
              .map(String),
          ),
        }
      }
    }
    if (!floor) return [...parts]
    return parts.filter((part) => {
      const id = String(part.part_id)
      const runId = typeof part.run_id === 'number' ? String(part.run_id) : null
      if (runId != null && floor.runIds.has(runId)) return true
      return compareChatIds(id, floor.id) >= 0
    })
  }

  function applyExecutionStatus(st: chatApi.SessionExecutionStatus, promoteInRecent = true) {
    const sid = st.session.id
    const controlVersion = st.controlVersion
    const previous = executionControlVersions.get(sid)
    // Metadata versions do not advance for execution/queue/tool transitions.
    // All projections from one control snapshot must pass the same gate,
    // including a delayed mutation acknowledgement arriving after a GET.
    if (controlVersion !== undefined && (!Number.isSafeInteger(controlVersion) || controlVersion < 0)) return false
    if (previous !== undefined && (controlVersion === undefined || controlVersion < previous)) return false
    if (Number(getSessionById(sid)?.version || 0) > Number(st.session.version || 0)) return false
    if ((interactiveBySession.value[sid]?.version ?? -1) > Number(st.session.version || 0)) return false
    if (controlVersion !== undefined) executionControlVersions.set(sid, controlVersion)
    // Shells may carry the real pending-operation parts. Merge them before
    // attention so the request is rendered on its durable owner immediately.
    mergeExecutionParts(sid, st.parts)
    interactiveBySession.value[sid] = {
      version: Number(st.session.version || 0),
      requests: interactiveRequests(sessionStateRequests(st.state), sid),
    }
    upsertSessionCache(st.session, true, promoteInRecent ? 'promote' : 'existing')
    applyAttention(sid, st.state)
    const execution = {
      ...st.execution,
      queued_messages: st.queuedMessages || [],
      queue_paused: Boolean(st.queuePaused),
    }
    if (execution && typeof execution === 'object') {
      sessionExecutionBySession.value = {
        ...sessionExecutionBySession.value,
        [sid]: { ...execution },
      }
      const providerID = readString(execution.model_provider_id as JsonValue)
      const adapterID = readString(execution.model_adapter_id as JsonValue)
      const modelID = readString(execution.model_id as JsonValue)
      const thinkingMode = readString(execution.model_thinking_mode as JsonValue)
      const speedMode = readString(execution.model_speed_mode as JsonValue)
      const verbosity = readString(execution.model_verbosity as JsonValue)
      // This is the complete effective projection. A cleared mode or adapter
      // must retire the previous value when a profile or model changes.
      upsertSessionRunConfig(sid, {
        providerID: providerID || undefined,
        adapterID: adapterID || undefined,
        modelID: modelID || undefined,
        thinkingMode: thinkingMode || undefined,
        speedMode: speedMode || undefined,
        verbosity: verbosity || undefined,
      })
    }

    if (st.usage && typeof st.usage === 'object') {
      sessionUsageBySession.value = {
        ...sessionUsageBySession.value,
        [sid]: { ...st.usage },
      }
    }
    return true
  }

  function applyExecutionResource(
    state: chatApi.AgenaExecutionState | null,
    generation: number,
    promoteInRecent = true,
  ): Session | null {
    if (!state || generation !== transcriptCacheGeneration) return null
    const session = chatApi.toSession(state.session)
    if (!session || deletedSessions.has(session.id)) return null
    executionWriteEpoch.set(session.id, (executionWriteEpoch.get(session.id) ?? 0) + 1)
    executionObservations.delete(session.id)
    applyExecutionStatus(
      {
        controlVersion: state.latest_event_seq ?? undefined,
        session,
        state: normalizeSessionState(session.state),
        parts: state.parts || [],
        execution: state.execution,
        usage: state.usage,
        queuedMessages: state.queued_messages || [],
        queuePaused: Boolean(state.queue_paused),
      },
      promoteInRecent,
    )
    return getSessionById(session.id)
  }

  async function refreshExecutionStatus(sessionId: string, forceFresh = false) {
    const sid = (sessionId || '').trim()
    if (!sid) return

    const existing = refreshExecutionInFlightBySession.get(sid)
    if (existing) {
      if (forceFresh) await existing.catch(() => undefined)
      else {
        await existing
        return
      }
    }

    const request = refreshExecutionStatusInternal(sid, forceFresh)
    refreshExecutionInFlightBySession.set(sid, request)
    try {
      await request
    } finally {
      if (refreshExecutionInFlightBySession.get(sid) === request) {
        refreshExecutionInFlightBySession.delete(sid)
      }
    }
  }

  /** Translate canonical session.state.data.requests into the AttentionEvent shape. */
  function attentionFromPendingRequests(sessionId: string, requests: JsonValue[]): AttentionEvent | null {
    const sid = (sessionId || '').trim()
    if (!sid || !Array.isArray(requests) || requests.length === 0) return null
    for (const raw of requests) {
      const rec = asRecord(raw)
      const outerKind = readString(rec.kind as JsonValue).toLowerCase()
      const inputKind = readString(rec.input_kind as JsonValue)
      const requestId = readString(rec.request_id as JsonValue)
      if (!requestId) continue
      // PendingInteractiveRequest serializes its envelope as
      // { kind: "user_input", input_kind: "review" | "ask_user", ... }.
      // Keep both values distinct: the outer kind selects the reply family,
      // while input_kind controls the inline transcript layout.
      const isUserInput = outerKind === 'user_input'
      if (isUserInput) {
        const title = readString(rec.title as JsonValue) || String(i18n.global.t('chat.attention.title.question'))
        const body = readString(rec.body_markdown as JsonValue)
        const rawQuestions = rec.questions
        const questions = Array.isArray(rawQuestions)
          ? rawQuestions
              .map((q, index) => {
                const qr = asRecord(q)
                const header =
                  readString(qr.header as JsonValue) ||
                  title ||
                  String(i18n.global.t('chat.attention.ui.numberedQuestion', { count: index + 1 }))
                const question =
                  readString(qr.question as JsonValue) ||
                  String(i18n.global.t('chat.attention.ui.numberedQuestion', { count: index + 1 }))
                const options = Array.isArray(qr.options)
                  ? qr.options
                      .map((o) => {
                        const or = asRecord(o)
                        return {
                          label: readString(or.label as JsonValue),
                          description: readString(or.description as JsonValue),
                          custom: or.custom === true,
                        }
                      })
                      .filter((o) => Boolean(o.label))
                  : []
                const multiple = qr.multiple === true
                const allowCustom = qr.allow_custom === true
                return {
                  question_id: String(index),
                  header,
                  question,
                  options,
                  multiple,
                  allow_custom: allowCustom,
                }
              })
              .filter((q) => Boolean(q.question))
          : []
        if (questions.length === 0) continue
        return {
          kind: 'question',
          at: Date.now(),
          payload: {
            type: 'question.asked',
            properties: {
              id: requestId,
              title,
              body_markdown: body,
              input_kind: inputKind,
              questions,
              // Keep the canonical request available to any status/debug
              // consumer. The transcript itself reads the operation-owned
              // request, but attention projection must not discard fields.
              request: rec,
            },
          },
        }
      }
      if (outerKind !== 'permission') continue
      const action = asRecord(rec.action as JsonValue)
      const toolName = readString(action.tool_name as JsonValue)
      const actionKind = readString(action.kind as JsonValue)
      const targetPath = readString(action.target_path as JsonValue)
      const target = readString(action.target as JsonValue)
      const reason = readString(rec.reason as JsonValue)
      const permission = toolName || actionKind || target || reason || 'permission'
      const patterns: string[] = []
      if (targetPath) patterns.push(targetPath)
      else if (target) patterns.push(target)
      return {
        kind: 'permission',
        at: Date.now(),
        payload: {
          type: 'permission.asked',
          properties: {
            id: requestId,
            permission,
            patterns,
            always: [],
            // Keep the full state request available to the transcript and inline UI.
            // Sidebar/command consumers use the compact fields above.
            request: rec,
          },
        },
      }
    }
    return null
  }

  function applyAttention(sid: string, state: SessionState) {
    const next = attentionFromPendingRequests(sid, sessionStateRequests(state) as JsonValue[])
    if (next) {
      attentionBySession.value = { ...attentionBySession.value, [sid]: next }
      const requestId = readString(asRecord(next.payload.properties).id as JsonValue)
      const owner = getPendingInteraction(sid, requestId, 'user_input')?.sessionId || sid
      if (next.kind === 'question' && requestId && presentedInteractiveRequestBySession.get(owner) !== requestId) {
        presentedInteractiveRequestBySession.set(owner, requestId)
        const generation = transcriptCacheGeneration
        void chatApi.presentInteractiveRequest(owner, requestId).then((resource) => {
          applyExecutionResource(resource, generation)
        })
      }
    } else {
      if (attentionBySession.value[sid]) {
        const nextMap = { ...attentionBySession.value }
        delete nextMap[sid]
        attentionBySession.value = nextMap
      }
      presentedInteractiveRequestBySession.delete(sid)
    }
  }

  function clearAttention(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (attentionBySession.value[sid]) {
      const next = { ...attentionBySession.value }
      delete next[sid]
      attentionBySession.value = next
    }
    presentedInteractiveRequestBySession.delete(sid)
  }

  const selectedAttention = computed(() => {
    const sid = selectedSessionId.value
    if (!sid) return null
    return attentionBySession.value[sid] ?? null
  })

  const selectedSessionRunConfig = computed(() => {
    const sid = selectedSessionId.value
    if (!sid) return null
    return sessionRunConfigBySession.value[sid] ?? null
  })

  const selectedSessionUsage = computed(() => {
    const sid = selectedSessionId.value
    if (!sid) return null
    return sessionUsageBySession.value[sid] ?? null
  })

  const selectedSessionExecution = computed(() => {
    const sid = selectedSessionId.value
    if (!sid) return null
    return sessionExecutionBySession.value[sid] ?? null
  })

  function getMessagesForSession(sessionId: string | null | undefined): MessageEntry[] {
    const sid = String(sessionId || '').trim()
    if (!sid) return []
    const list = messagesBySession.value[sid]
    return Array.isArray(list) ? list : []
  }

  function getSessionDirectory(sessionId: string | null | undefined): string | null {
    const sid = String(sessionId || '').trim()
    return sid ? sessionDirectoryBySessionId.value[sid] || null : null
  }

  function getSessionState(sessionId: string | null | undefined): SessionState {
    return getSessionById(sessionId)?.state || { kind: 'ready', data: {} }
  }

  function getSessionHistory(sessionId: string | null | undefined) {
    const sid = String(sessionId || '').trim()
    if (!sid) return { loading: false, exhausted: false, limit: 0 }
    return {
      loading: Boolean(historyLoadingBySession.value[sid]),
      exhausted: Boolean(historyExhaustedBySession.value[sid]),
      limit: typeof historyLimitBySession.value[sid] === 'number' ? Number(historyLimitBySession.value[sid]) : 0,
      userMessageCount:
        typeof historyUserMessageCountBySession.value[sid] === 'number'
          ? Number(historyUserMessageCountBySession.value[sid])
          : null,
    }
  }

  function getSessionAttention(sessionId: string | null | undefined): AttentionEvent | null {
    const sid = String(sessionId || '').trim()
    return sid ? attentionBySession.value[sid] || null : null
  }

  function getSessionRunConfig(sessionId: string | null | undefined): SessionRunConfig | null {
    const sid = String(sessionId || '').trim()
    return sid ? sessionRunConfigBySession.value[sid] || null : null
  }

  function getSessionUsage(sessionId: string | null | undefined): SessionUsage | null {
    const sid = String(sessionId || '').trim()
    return sid ? sessionUsageBySession.value[sid] || null : null
  }

  function getSessionExecution(
    sessionId: string | null | undefined,
  ): NonNullable<chatApi.AgenaExecutionState['execution']> | null {
    const sid = String(sessionId || '').trim()
    return sid ? sessionExecutionBySession.value[sid] || null : null
  }

  // ─── session CRUD ─────────────────────────────────────────────────────────

  async function createSession(opts?: {
    workspaceId?: number
    workspacePath?: string
    title?: string
    parentId?: number
    profile?: string
  }): Promise<Session | null> {
    if (createSessionInFlight) return await createSessionInFlight
    createSessionInFlight = (async () => {
      try {
        let workspaceId = Number(opts?.workspaceId)
        if (!Number.isSafeInteger(workspaceId) || workspaceId <= 0) {
          let workspacePath = String(opts?.workspacePath || directoryStore.currentDirectory || '').trim()
          if (!workspacePath) workspacePath = await chatApi.getRuntimeWorkspaceRoot()
          const workspace = await chatApi.resolveWorkspace(workspacePath)
          workspaceId = workspace.id
        }
        const title = String(opts?.title || i18n.global.t('chat.sidebar.directoryActions.newSession.label')).trim()
        const created = await chatApi.createSession({
          workspaceId,
          title: title || 'New session',
          autoTitle: !String(opts?.title || '').trim(),
          ...(opts?.profile !== undefined ? { profile: opts.profile } : {}),
          ...(typeof opts?.parentId === 'number' ? { parentId: opts.parentId } : {}),
        })
        upsertSessionCache(created)
        if (created?.id) {
          await selectSession(created.id)
        }
        return created
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err)
        pushErrorToastWithDedupe('create-session', msg || 'Failed to create session', 4500, 2000)
        return null
      } finally {
        createSessionInFlight = null
      }
    })()
    return await createSessionInFlight
  }

  /**
   * Delete a conversation, stopping its work first when asked to.
   *
   * The server soft-deletes a session and settles any queued or running work
   * inside the same kernel command, so a plain delete never leaves orphans.
   * `stopFirst` exists for the confirmed "stop and delete" path: it fences the
   * queue and cancels the live attempt before the row is removed, so the
   * transcript never disappears while a provider is still streaming into it.
   */
  async function deleteSession(sessionId: string, options?: { stopFirst?: boolean }) {
    const sid = (sessionId || '').trim()
    if (!sid) return

    if (options?.stopFirst) {
      const brief = await chatApi.cancelSession(sid, null)
      // An already-finished run needs no second stop; a mismatched execution
      // means a newer run took over, so the delete must not claim it stopped.
      if (brief.result === 'execution_mismatch') {
        throw new Error('This conversation started new work; review it before deleting.')
      }
    }
    await chatApi.deleteSession(sid)
    forgetSession(sid)
  }

  /** Whether the session currently has a live execution worth stopping. */
  function sessionIsBusy(sessionId: string): boolean {
    // The chat store keeps session state on its own session objects, so this
    // reads the same value the sidebar's status dot uses.
    return sessionStateIsBusy(getSessionById((sessionId || '').trim())?.state)
  }

  function forgetSession(sid: string) {
    if (mcpAppContexts.delete(sid)) mcpAppContextRevision.value += 1
    transcriptCache.remove(sid)
    evictedTranscriptSessions.delete(sid)
    transcriptObservations.delete(sid)
    transcriptRecovery.delete(sid)
    executionRecovery.delete(sid)
    executionObservations.delete(sid)
    executionWriteEpoch.delete(sid)
    executionControlVersions.delete(sid)
    delete interactiveBySession.value[sid]
    delete interactionDrafts.value[sid]
    useBtwStore().clear(sid)
    deletedSessions.add(sid)
    messageRevalidators.get(sid)?.dispose()
    statusRevalidators.get(sid)?.dispose()
    messageRevalidators.delete(sid)
    statusRevalidators.delete(sid)
    clearMessageRefreshRetry(sid)
    refreshMessagesRequestSeqBySession.delete(sid)

    if (selectedSessionId.value === sid) {
      selectedSessionId.value = null
    }
    // A deleted conversation cannot be a target for session-scoped settings.
    if (readLastSessionId() === sid) clearLastSessionId()

    clearAttention(sid)

    {
      const nextById = { ...sessionsById.value }
      delete nextById[sid]
      sessionsById.value = nextById
    }
    {
      const next = { ...sessionDirectoryBySessionId.value }
      delete next[sid]
      sessionDirectoryBySessionId.value = next
    }
    {
      const next = { ...sessionRunConfigBySession.value }
      delete next[sid]
      sessionRunConfigBySession.value = next
      runConfigPersister.persistSoon()
    }
    {
      const next = { ...sessionUsageBySession.value }
      delete next[sid]
      sessionUsageBySession.value = next
    }
    {
      const next = { ...sessionExecutionBySession.value }
      delete next[sid]
      sessionExecutionBySession.value = next
    }
    clearMessagesHydrated(sid)
    clearComposerDraft(sid)
    {
      const next = { ...messagesBySession.value }
      delete next[sid]
      messagesBySession.value = next
    }
    {
      const next = { ...historyLimitBySession.value }
      delete next[sid]
      historyLimitBySession.value = next
    }
    {
      const next = { ...historyUserMessageCountBySession.value }
      delete next[sid]
      historyUserMessageCountBySession.value = next
    }
    {
      const next = { ...historyLoadingBySession.value }
      delete next[sid]
      historyLoadingBySession.value = next
    }
    {
      const next = { ...historyExhaustedBySession.value }
      delete next[sid]
      historyExhaustedBySession.value = next
    }
    {
      const next = { ...historyCursorBySession.value }
      delete next[sid]
      historyCursorBySession.value = next
    }
    {
      const next = { ...historyOlderLoadedBySession.value }
      delete next[sid]
      historyOlderLoadedBySession.value = next
    }

    sessions.value = sessions.value.filter((s) => s?.id !== sid)
  }

  async function renameSession(sessionId: string, title: string) {
    const sid = (sessionId || '').trim()
    const trimmed = (title || '').trim()
    if (!sid || !trimmed) return null
    const updated = await updateSessionMetadata(sid, { title: trimmed })
    return updated
  }

  async function updateSessionMetadata(
    sessionId: string,
    patch: { title?: string; favorite?: boolean; pinned?: boolean },
  ) {
    const sid = (sessionId || '').trim()
    if (!sid || Object.keys(patch).length === 0) return null
    const updated = await chatApi.patchSessionMetadata(sid, patch)
    upsertSessionCache(updated)
    return updated
  }

  // ─── send / abort ─────────────────────────────────────────────────────────

  function reconcileExecutionAfterWrite(sid: string) {
    transcriptRecovery.delete(sid)
    executionRecovery.delete(sid)
    // The API has invalidated only this session and its list projections.
    // Keep a trailing read when an earlier status/transcript read is active.
    messageRevalidator(sid).invalidate(0)
    scheduleSessionStatusRefresh(sid, 0)
  }

  function buildDocument(opts: { text?: string; parts?: JsonValue[] }): JsonValue[] {
    const trimmed = (opts.text || '').trim()
    const providedParts = Array.isArray(opts.parts) ? opts.parts : []
    const document: JsonValue[] = []
    for (const p of providedParts) {
      const rec = asRecord(p)
      const ty = readString(rec.type as JsonValue)
      if (ty === 'text' || ty === 'activity') document.push(p)
      else if (typeof p === 'string') document.push({ type: 'text', text: p })
    }
    if (trimmed) {
      const hasText = document.some((d) => {
        const rec = asRecord(d)
        return readString(rec.type as JsonValue) === 'text'
      })
      if (!hasText) document.push({ type: 'text', text: trimmed })
    }
    return document
  }

  function buildRunOptions(opts: {
    providerID?: string
    adapterID?: string
    modelID?: string
    thinkingMode?: string
    speedMode?: string
    verbosity?: string
  }): chatApi.RunOptionsPayload {
    const providerID = (opts.providerID || '').trim()
    const adapterID = (opts.adapterID || '').trim()
    const modelID = (opts.modelID || '').trim()
    const options: chatApi.RunOptionsPayload = {}
    if (providerID && modelID) {
      const model: chatApi.AgenaModelRef = {
        provider_id: providerID,
        ...(adapterID ? { adapter_id: adapterID } : {}),
        model_id: modelID,
      }
      options.model = model
    }
    const thinkingMode = String(opts.thinkingMode || '').trim()
    const speedMode = String(opts.speedMode || '').trim()
    const verbosity = String(opts.verbosity || '').trim()
    if (thinkingMode) options.thinking_mode = thinkingMode
    if (speedMode) options.speed_mode = speedMode
    if (verbosity) options.verbosity = verbosity
    return options
  }

  function hasMcpAppContext(sessionId: string, partId: string): boolean {
    // Keep the transcript card in sync with consumption by the composer.
    void mcpAppContextRevision.value
    const context = mcpAppContexts.get(sessionId)?.get(partId)
    return !!context && context.scope === sessionRoutingScope() && !context.sending
  }

  function setMcpAppContext(sessionId: string, partId: string, text: string, media?: McpAppMedia[]): boolean {
    const entries = mcpAppContexts.get(sessionId) || new Map<string, StagedMcpAppContext>()
    if (!text && !media?.length) {
      entries.delete(partId)
      if (!entries.size) mcpAppContexts.delete(sessionId)
    } else {
      if (mcpAppContexts.size >= 32 && !mcpAppContexts.has(sessionId)) return false
      if (entries.size >= 4 && !entries.has(partId)) return false
      if (media?.length) {
        let bytes = media.reduce((total, file) => total + file.blob.size, 0)
        const replaced = entries.get(partId)
        for (const session of mcpAppContexts.values()) {
          for (const context of session.values()) {
            if (context === replaced && !context.sending) continue
            bytes += context.media?.reduce((total, file) => total + file.blob.size, 0) ?? 0
          }
        }
        if (bytes > MAX_STAGED_MCP_APP_MEDIA_BYTES) return false
      }
      entries.set(partId, { text, media, scope: sessionRoutingScope(), sending: false })
      mcpAppContexts.set(sessionId, entries)
    }
    mcpAppContextRevision.value += 1
    return true
  }

  async function appendMcpAppMedia(
    sessionId: string,
    document: JsonValue[],
    media: McpAppMedia[],
    assertCurrent: () => void,
    signal?: AbortSignal,
  ) {
    for (const file of media) {
      assertCurrent()
      const uploaded = await chatApi.uploadSessionFile(
        Number(sessionId),
        { filename: file.filename, blob: file.blob, mime: file.blob.type },
        signal,
      )
      assertCurrent()
      if (uploaded.session_id !== Number(sessionId) || !uploaded.path || !uploaded.sha256) {
        throw new Error(i18n.global.t('chat.mcpApp.unavailable'))
      }
      document.push(
        resourceComposerNode({
          path: uploaded.path,
          filename: file.filename,
          mime: file.blob.type,
          size: uploaded.size_bytes,
          sha256: uploaded.sha256,
          delivery: 'model_input',
        }),
      )
    }
  }

  async function sendMessage(
    sessionId: string,
    opts: {
      text?: string
      parts?: JsonValue[]
      appMedia?: McpAppMedia[]
      signal?: AbortSignal
      providerID?: string
      adapterID?: string
      modelID?: string
      thinkingMode?: string
      speedMode?: string
      verbosity?: string
    },
  ) {
    const sid = (sessionId || '').trim()
    const document = buildDocument(opts)
    if (!document.length && !opts.appMedia?.length) return null
    const scope = sessionRoutingScope()
    const generation = transcriptCacheGeneration
    const pending = mcpAppContexts.get(sid)
    const context = [...(pending ?? [])].filter(([, entry]) => entry.scope === scope && !entry.sending)
    if (context.length) {
      for (const [, entry] of context) entry.sending = true
      mcpAppContextRevision.value += 1
    }
    function assertCurrent() {
      opts.signal?.throwIfAborted()
      if (generation !== transcriptCacheGeneration || scope !== sessionRoutingScope() || sessionWasDeleted(sid)) {
        throw new DOMException('Conversation changed before sending', 'AbortError')
      }
    }
    let submitted = false
    let state
    try {
      const appMediaCount =
        (opts.appMedia?.length ?? 0) + context.reduce((count, [, entry]) => count + (entry.media?.length ?? 0), 0)
      if (appMediaCount) {
        const resourceCount = document.filter((node) => {
          const activity = asRecord(asRecord(node).activity)
          return asRecord(activity.payload).activity_type === 'resource'
        }).length
        if (appMediaCount + resourceCount > MAX_ATTACHMENTS) {
          throw new Error(i18n.global.t('chat.attachments.errors.tooMany', { count: MAX_ATTACHMENTS }))
        }
        if (opts.appMedia?.length) await appendMcpAppMedia(sid, document, opts.appMedia, assertCurrent, opts.signal)
      }
      for (const [, entry] of context) {
        document.push({ type: 'text', text: `\n\n[MCP App context approved by the user]\n${entry.text}` })
        if (entry.media?.length) await appendMcpAppMedia(sid, document, entry.media, assertCurrent, opts.signal)
      }
      assertCurrent()
      state = await chatApi.sendMessage(sid, { document, ...buildRunOptions(opts) })
      submitted = true
    } finally {
      const active = mcpAppContexts.get(sid)
      if (active && context.length) {
        for (const [part, entry] of context) {
          if (active.get(part) !== entry) continue
          if (submitted) active.delete(part)
          else entry.sending = false
        }
        if (!active.size) mcpAppContexts.delete(sid)
        mcpAppContextRevision.value += 1
      }
    }
    if (generation !== transcriptCacheGeneration || sessionWasDeleted(sid)) return state
    applyExecutionResource(state, generation)
    // The acknowledgement is durable even if the SSE patch was lost.
    reconcileExecutionAfterWrite(sid)
    return state
  }

  async function sendText(sessionId: string, text: string) {
    await sendMessage(sessionId, { text })
  }

  /** Steer an active run with a composer document (text, attachments, skills) instead of queueing a turn. */
  async function steerMessage(sessionId: string, input: string | JsonValue[]) {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    const parts: JsonValue[] =
      typeof input === 'string' ? (input.trim() ? [{ type: 'text', text: input.trim() }] : []) : input
    if (parts.length === 0) return null
    const generation = transcriptCacheGeneration
    const state = await chatApi.steerSession(sid, parts)
    if (generation !== transcriptCacheGeneration || sessionWasDeleted(sid)) return state
    applyExecutionResource(state, generation)
    reconcileExecutionAfterWrite(sid)
    return state
  }

  async function continueSession(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    const generation = transcriptCacheGeneration
    const state = await chatApi.continueSession(sid, buildRunOptions({}))
    if (!applyExecutionResource(state, generation)) return
    reconcileExecutionAfterWrite(sid)
  }

  async function setSessionSelection(sessionId: string, options: chatApi.RunOptionsPayload) {
    const sid = sessionId.trim()
    const generation = transcriptCacheGeneration
    const state = await chatApi.setSessionSelection(sid, options)
    if (applyExecutionResource(state, generation)) reconcileExecutionAfterWrite(sid)
    return state
  }

  async function setSessionPermission(sessionId: string, permission: JsonValue) {
    return persistSessionPermission(sessionId, (id) => chatApi.setSessionPermission(id, permission))
  }

  async function setSessionPermissionProfile(sessionId: string, profile: string | null) {
    return persistSessionPermission(sessionId, (id) => chatApi.setSessionPermissionProfile(id, profile))
  }

  async function persistSessionPermission(
    sessionId: string,
    write: (id: string) => ReturnType<typeof chatApi.setSessionPermission>,
  ) {
    const sid = sessionId.trim()
    const generation = transcriptCacheGeneration
    const state = await write(sid)
    // Editing a policy updates an existing row without opening or promoting its conversation.
    if (applyExecutionResource(state, generation, false)) reconcileExecutionAfterWrite(sid)
    return state
  }

  async function uploadWorkspaceAttachment(
    sessionId: string,
    input: { filename: string; dataBase64?: string; blob?: Blob; mime?: string },
  ) {
    const sid = String(sessionId || '').trim()
    if (!sid) throw new Error(i18n.global.t('chat.errors.sessionRequiredForAttachments'))
    if (isAcpSessionId(sid)) return await chatApi.uploadSessionFile(Number(sid), input)
    let session = getSessionById(sid)
    if (!session) {
      session = await chatApi.getSession(sid)
      upsertSessionCache(session)
    }
    if (session.workspace_id == null) return await chatApi.uploadSessionFile(Number(sid), input)
    const workspaceId = Number(session.workspace_id)
    if (!Number.isSafeInteger(workspaceId) || workspaceId <= 0) {
      throw new Error(i18n.global.t('chat.errors.sessionWorkspaceInvalid'))
    }
    return await chatApi.uploadWorkspaceFile(workspaceId, input)
  }

  async function resolveSessionWorkspace(sessionId: string): Promise<{ id: number; path: string }> {
    const sid = String(sessionId || '').trim()
    if (!sid) throw new Error(i18n.global.t('chat.errors.sessionRequired'))
    let session = getSessionById(sid)
    if (!session) {
      session = await chatApi.getSession(sid)
      upsertSessionCache(session)
    }
    const workspace = await workspaceForSession(session)
    if (!workspace) {
      throw new Error(i18n.global.t('chat.errors.sessionWorkspaceInvalid'))
    }
    return workspace
  }

  /**
   * A user-send message left the durable session (withdrawn send, failed-send
   * rollback). Messages carry their own server ordinals, so nothing needs
   * renumbering; only the authoritative total has to shrink.
   */
  function decrementUserMessageCount(sessionId: string, removed: MessageEntry | undefined) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (String(removed?.info?.role || '') !== 'user') return
    if (removed && isQueueOnlyMessage(removed)) return
    const ordinal = removed?.info?.userMessageOrdinal
    const current = historyUserMessageCountBySession.value[sid]
    const nextCount =
      typeof current === 'number' && current > 0
        ? current - 1
        : typeof ordinal === 'number' && ordinal > 0
          ? ordinal - 1
          : null
    if (nextCount == null) return
    historyUserMessageCountBySession.value = {
      ...historyUserMessageCountBySession.value,
      [sid]: nextCount,
    }
  }

  function removeMessageForRun(sessionId: string, runId: number) {
    const sid = (sessionId || '').trim()
    if (!sid || !Number.isFinite(runId)) return
    const list = messagesBySession.value[sid]
    if (!Array.isArray(list)) return
    const removed = list.find((message) => Number(message?.info?.runId) === runId)
    const retained = list.filter((message) => Number(message?.info?.runId) !== runId)
    if (retained.length === list.length) return
    setSessionMessages(sid, retained)
    decrementUserMessageCount(sid, removed)
  }

  async function abortSession(sessionId: string): Promise<chatApi.CancellationOutcome | null> {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    const generation = transcriptCacheGeneration
    try {
      // One backend stop fences the queue before cancelling its current owner.
      const outcome = await chatApi.cancelSession(sid, null)
      const after = await chatApi.getSessionExecutionStatus(sid, true)
      if (generation !== transcriptCacheGeneration || deletedSessions.has(sid)) return outcome
      if (after) applyExecutionStatus(after)
      await reconcileExecutionParts(sid).catch(() => messageRevalidator(sid).invalidate(0))
      if (typeof outcome.restored_user_run_id === 'number') {
        removeMessageForRun(sid, outcome.restored_user_run_id)
      }
      reconcileExecutionAfterWrite(sid)
      return outcome
    } catch {
      return null
    }
  }

  async function editQueuedMessage(sid: string, executionId: string, revision: number, document: JsonValue) {
    const generation = transcriptCacheGeneration
    try {
      const state = await chatApi.editQueuedMessage(sid, executionId, revision, document)
      if (applyExecutionResource(state, generation)) {
        // Queue identities remain stable; explicitly refresh their edited bodies.
        const queue = state.queued_messages || []
        const ids = queue.map((item) => item.message_id)
        if (ids.length) {
          await reconcileLoadedParts(sid, ids.map(String)).catch(() => messageRevalidator(sid).invalidate(0))
        }
      }
    } finally {
      reconcileExecutionAfterWrite(sid)
    }
  }

  async function deleteQueuedMessage(sid: string, executionId: string) {
    const generation = transcriptCacheGeneration
    try {
      const state = await chatApi.deleteQueuedMessage(sid, executionId)
      if (applyExecutionResource(state, generation)) await reconcileExecutionParts(sid)
    } finally {
      reconcileExecutionAfterWrite(sid)
    }
  }

  async function steerQueuedMessage(sid: string, executionId: string) {
    const generation = transcriptCacheGeneration
    try {
      const state = await chatApi.steerQueuedMessage(sid, executionId)
      if (applyExecutionResource(state, generation)) await reconcileExecutionParts(sid)
    } finally {
      reconcileExecutionAfterWrite(sid)
    }
  }

  async function updateMessageQueue(sid: string, action: 'pause' | 'resume' | 'clear') {
    const generation = transcriptCacheGeneration
    try {
      const state = await chatApi.updateMessageQueue(sid, action)
      if (applyExecutionResource(state, generation)) await reconcileExecutionParts(sid)
    } finally {
      reconcileExecutionAfterWrite(sid)
    }
  }

  // ─── interactive replies ──────────────────────────────────────────────────

  async function refreshInteractiveState(sid: string, generation: number) {
    const epoch = executionWriteEpoch.get(sid) ?? 0
    const state = await chatApi.getSessionExecutionStatus(sid, true)
    if (generation !== transcriptCacheGeneration || deletedSessions.has(sid)) return false
    if (!state) throw new Error(i18n.global.t('chat.errors.statusRefreshFailed'))
    if (
      state.controlVersion !== undefined ||
      epoch === (executionWriteEpoch.get(sid) ?? 0) ||
      Number(state.session.version || 0) > Number(getSessionById(sid)?.version || 0)
    )
      applyExecutionStatus(state)
    // Reply eligibility comes from this state read. Repairing an old owner's
    // history is independent and must not undo a known lifecycle transition.
    await reconcileExecutionParts(sid).catch(() => messageRevalidator(sid).invalidate(0))
    return true
  }

  async function replyToInteraction(
    sessionId: string,
    requestId: string,
    kind: InteractiveRequestKind,
    send: (owner: string, pending: InteractiveRequest) => Promise<chatApi.AgenaExecutionState>,
  ) {
    const sid = sessionId.trim()
    if (!sid || !requestId.trim()) return false
    const generation = transcriptCacheGeneration
    if (!(await refreshInteractiveState(sid, generation))) return false
    let pending = getPendingInteraction(sid, requestId, kind)
    const owner = pending?.sessionId || sid
    // Parent attention can include a delegated session's request. Resolve its
    // actual owner from the typed context, never from the opaque request id.
    if (pending && owner !== sid) {
      if (!(await refreshInteractiveState(owner, generation))) return false
      pending = getPendingInteraction(owner, requestId, kind)
    }
    if (!pending) {
      toasts.push('info', i18n.global.t('chat.attention.ui.requestNoLongerPending'))
      return false
    }
    let updated: chatApi.AgenaExecutionState
    try {
      updated = await send(owner, pending)
    } catch (error) {
      if (!(error instanceof ApiError) || error.code !== 'interaction.request_not_pending') throw error
      // The request can resolve between preflight and commit. This is a
      // lifecycle conflict: reload its facts and retire the controls.
      if (!(await refreshInteractiveState(owner, generation))) return false
      if (owner !== sid) await refreshInteractiveState(sid, generation)
      reconcileExecutionAfterWrite(owner)
      if (owner !== sid) reconcileExecutionAfterWrite(sid)
      toasts.push('info', i18n.global.t('chat.attention.ui.requestNoLongerPending'))
      return false
    }
    if (!applyExecutionResource(updated, generation)) return false
    reconcileExecutionAfterWrite(owner)
    if (owner !== sid) reconcileExecutionAfterWrite(sid)
    // The reply is committed. A failed history refresh must not report that
    // approval failed or invite the user to send it again.
    await reconcileExecutionParts(owner).catch(() => messageRevalidator(owner).invalidate(0))
    if (owner !== sid) await refreshInteractiveState(sid, generation).catch(() => scheduleSessionStatusRefresh(sid, 0))
    return true
  }

  async function replyPermission(
    sessionId: string,
    requestId: string,
    reply: 'once' | 'always' | 'reject' | 'reject_always',
    message?: string,
  ) {
    return replyToInteraction(sessionId, requestId, 'permission', (owner) =>
      chatApi.replyPermission(owner, requestId, reply, message),
    )
  }

  async function replyQuestion(sessionId: string, requestId: string, answers: string[][]) {
    return replyToInteraction(sessionId, requestId, 'user_input', (owner, pending) => {
      const answersMap: Record<string, string[]> = {}
      const questions = Array.isArray(pending.request.questions) ? pending.request.questions : []
      questions.forEach((_, index) => {
        // The user-input reply contract is indexed by question ordinal.
        if (answers[index]?.length) answersMap[String(index)] = answers[index]
      })
      return chatApi.replyQuestion(owner, requestId, answersMap)
    })
  }

  async function rejectQuestion(sessionId: string, requestId: string) {
    return replyToInteraction(sessionId, requestId, 'user_input', (owner) => chatApi.rejectQuestion(owner, requestId))
  }

  // ─── compact ──────────────────────────────────────────────────────────────

  async function compactSession(sessionId: string, options?: chatApi.RunOptionsPayload) {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    const generation = transcriptCacheGeneration
    const state = await chatApi.compactSession(sid, options ?? buildRunOptions({}))
    if (!applyExecutionResource(state, generation)) return null
    reconcileExecutionAfterWrite(sid)
    return state
  }

  // ─── clear ────────────────────────────────────────────────────────────────

  /**
   * Start a conversation over without deleting stored history. Both modes
   * re-read the session: `history` retires the transcript the client shows,
   * `context_only` keeps it and only restarts the prompt.
   */
  async function clearSession(sessionId: string, mode: chatApi.SessionClearMode = 'history') {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    await chatApi.clearSession(sid, mode)
    if (mcpAppContexts.delete(sid)) mcpAppContextRevision.value += 1
    clearMessagesHydrated(sid)
    messagesBySession.value = { ...messagesBySession.value, [sid]: [] }
    transcriptCache.remove(sid)
    evictedTranscriptSessions.delete(sid)
    await refreshMessages(sid)
    void refreshExecutionStatus(sid).catch(() => scheduleSessionStatusRefresh(sid))
  }

  // ─── fork ─────────────────────────────────────────────────────────────────

  async function forkSession(sessionId: string, opts?: { at_message_id?: number; conversation_mode?: 'side' }) {
    const sid = (sessionId || '').trim()
    if (!sid) return null
    const generation = transcriptCacheGeneration
    const state = await chatApi.forkSession(sid, opts)
    return applyExecutionResource(state, generation)
  }

  // ─── rewind (revert) ──────────────────────────────────────────────────────

  async function revertToMessage(
    sessionId: string,
    messageId: string,
    mode: chatApi.RewindMode = 'fork',
    restoreFiles = false,
  ) {
    const sid = (sessionId || '').trim()
    const atMessageId = Number((messageId || '').trim())
    if (!sid || !Number.isSafeInteger(atMessageId) || atMessageId <= 0) {
      throw new Error(i18n.global.t('chat.errors.sessionAndUserMessageRequired'))
    }
    const mid = String(atMessageId)
    let target = (messagesBySession.value[sid] ?? []).find((message) => message.info.id === mid)
    if (!target) {
      target = (await chatApi.listSessionMessages(sid)).find((message) => message.info.id === mid)
    }
    if (!target || target.info.role !== 'user' || target.info.runState !== 'completed') {
      throw new Error(i18n.global.t('chat.errors.rewindRequiresUserMessage'))
    }

    const generation = transcriptCacheGeneration
    const state = restoreFiles
      ? await chatApi.rewindSession(sid, atMessageId, mode, true)
      : await chatApi.rewindSession(sid, atMessageId, mode)
    const created = applyExecutionResource(state, generation)
    if (!created) return null
    if (mode === 'in_place') {
      // Truncation changes this session's membership. Drop the cached window
      // and its cursors so no retracted message survives a stale refresh.
      removedParts.delete(sid)
      historyOlderLoadedBySession.value = { ...historyOlderLoadedBySession.value, [sid]: false }
      historyCursorBySession.value = { ...historyCursorBySession.value, [sid]: null }
      historyExhaustedBySession.value = { ...historyExhaustedBySession.value, [sid]: true }
      clearMessagesHydrated(sid)
      await refreshMessages(sid, { replace: true, silent: true })
      return { session: created, message: target }
    }
    return { session: created, message: target }
  }

  // ─── composer helpers ─────────────────────────────────────────────────────

  function getComposerDraft(sessionId: string): string {
    const sid = (sessionId || '').trim()
    if (!sid) return ''
    const v = composerDraftBySession.value[sid]
    return typeof v === 'string' ? v : ''
  }

  function setComposerDraft(sessionId: string, text: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    composerDraftBySession.value[sid] = String(text ?? '')
  }

  function clearComposerDraft(sessionId: string) {
    const sid = (sessionId || '').trim()
    if (!sid) return
    if (Object.prototype.hasOwnProperty.call(composerDraftBySession.value, sid)) {
      const next = { ...composerDraftBySession.value }
      delete next[sid]
      composerDraftBySession.value = next
    }
  }

  function cacheSessions(entries: Array<(Partial<Session> & { id: string }) | null | undefined>) {
    for (const entry of entries) {
      upsertSessionCache(entry)
    }
  }

  /** Cache a settings/catalog lookup without opening or promoting a conversation. */
  function cacheSessionMetadata(entries: Array<(Partial<Session> & { id: string }) | null | undefined>) {
    for (const entry of entries) {
      if (!entry || typeof entry !== 'object') continue
      // Metadata lookups do not own execution state or trigger its reconciliation.
      // Keep any already ordered snapshot and leave the recent page untouched.
      const { state: _state, ...metadata } = entry
      upsertSessionCache(metadata, false, 'none')
    }
  }

  // ─── SSE applyEvent ───────────────────────────────────────────────────────

  /**
   * Consume an agena notification event (delivered by lib/sse connectSse).
   * The envelope has been normalized to `type` + `properties`:
   *
   *   session_changed  properties.kind = part_added|part_updated|part_removed|session_meta_updated
   *   runtime_signal   properties.kind / session_id / payload
   *   lagged           → full resync (handled by useAppRuntime onEvent too)
   *
   */
  function applyEvent(evt: SseEvent) {
    const t = evt.type || ''
    if (!t) return
    const props = asRecord(evt.properties)
    const changeKind = readString(props.kind as JsonValue)
    const sessionIdRaw = readNumber(props.session_id)
    const sid = sessionIdRaw != null ? String(sessionIdRaw) : readString(props.sessionId as JsonValue)

    if (t === 'session_changed') {
      if (sid && changeKind === 'session_deleted') {
        forgetSession(sid)
        return
      }
      // A fork shares part identities, but its inherited facts are frozen at
      // the branch boundary. Only the session named by the server owns this
      // update; another session's projection must be read through its API.
      if (deletedSessions.has(sid)) return
      if (sid && (changeKind === 'part_added' || changeKind === 'part_updated')) {
        const part = props.part
        // The global feed also carries sessions no pane has ever opened.
        // Keep their list invalidation, without materializing their history.
        if (
          !messagesBySession.value[sid] &&
          !visibleSessions.has(sid) &&
          selectedSessionId.value !== sid &&
          !refreshMessagesInFlightBySession.has(sid)
        ) {
          if (!props.resource_revisions && isRecord(part) && part.message_boundary === true)
            scheduleSessionsRefresh(800)
          return
        }
        if (isRecord(part)) {
          const partId = readNumber(part.part_id)
          if (partId != null && !removedParts.get(sid)?.has(String(partId))) {
            const runId = readNumber(part.run_id)
            const key = runId != null ? String(runId) : String(partId)
            const list = ensureSessionMessages(sid)
            transcriptCache.update(sid, String(partId), part)
            scheduleTranscriptEviction()
            const kind = readString(part.kind as JsonValue)

            const partIdStr = String(partId)
            // If a previously standalone notice/compaction part is now anchored
            // to a run boundary, remove its old single-entry wrapper first.
            for (let i = list.length - 1; i >= 0; i--) {
              const entry = list[i]
              if (!entry || entry.info.id === key) continue
              const pidx = (entry.parts || []).findIndex((p) => String(p.id) === partIdStr)
              if (pidx >= 0) {
                entry.parts.splice(pidx, 1)
                if (entry.parts.length === 0) list.splice(i, 1)
              }
            }
            if (part.message_boundary === true) {
              // New message (turn marker).
              const previousPosition = binarySearchById(list, String(partId), (m) => m.info.id)
              const previousMessage = previousPosition.found ? list[previousPosition.index] : undefined
              const wasInConversation = previousMessage && !isQueueOnlyMessage(previousMessage)
              const runState = readString(part.run_state as JsonValue) || readString(part.state as JsonValue)
              const content = asRecord(part.content)
              const info: MessageInfo = {
                id: String(partId),
                sessionID: sid,
                role: readString(part.role as JsonValue) || 'assistant',
                runId: partId,
                ...(typeof part.message_id === 'number' ? { messageId: part.message_id } : {}),
                revision: readNumber(part.revision) ?? 0,
                updatedAt: readNumber(part.updated_at_ms) ?? 0,
                ...(runState ? { runState } : {}),
                ...normalizeMessageIdentity(part),
                runContent: content,
                ...(isRunTerminal(runState) ? { finish: runState } : {}),
                time: { created: readNumber(part.created_at_ms) ?? Date.now() },
              }
              const providerID = readString(content.provider_id as JsonValue)
              const adapterID = readString(content.adapter_id as JsonValue)
              const modelID = readString(content.model_id as JsonValue)
              const turnId = readString(content.turn_id as JsonValue)
              const replyId = readString(content.reply_id as JsonValue)
              if (providerID) info.providerID = providerID
              if (adapterID) info.adapterID = adapterID
              if (modelID) info.modelID = modelID
              if (turnId) info.turnId = turnId
              if (replyId) info.replyId = replyId
              const ordinalRaw = readNumber(part.user_message_ordinal)
              if (ordinalRaw != null && ordinalRaw > 0) info.userMessageOrdinal = Math.floor(ordinalRaw)
              const boundaryEntry = upsertMessageEntryIn(list, info)
              const boundaryPart = normalizeAgenaPart(String(partId), sid, key, part as JsonValue)
              if (boundaryPart) upsertPart(boundaryEntry, boundaryPart, '')
              if (info.role === 'user' && !isQueueOnlyMessage(boundaryEntry)) {
                const currentCount = historyUserMessageCountBySession.value[sid]
                if (typeof info.userMessageOrdinal === 'number') {
                  // The newest user message's ordinal IS the session total, so a
                  // delivered ordinal is authoritative and idempotent under
                  // duplicate/replayed events.
                  historyUserMessageCountBySession.value = {
                    ...historyUserMessageCountBySession.value,
                    [sid]: Math.max(typeof currentCount === 'number' ? currentCount : 0, info.userMessageOrdinal),
                  }
                } else if (!wasInConversation && typeof currentCount === 'number') {
                  historyUserMessageCountBySession.value = {
                    ...historyUserMessageCountBySession.value,
                    [sid]: currentCount + 1,
                  }
                }
              }
              if (!props.resource_revisions) scheduleSessionsRefresh(800)
            } else {
              const existing = binarySearchById(list, key, (m) => m.info.id)
              if (existing.found && list[existing.index]) {
                const partOut = normalizeAgenaPart(String(partId), sid, key, part as JsonValue)
                if (partOut) {
                  upsertPart(list[existing.index], partOut, '')
                }
              } else {
                // Orphan content part before any run marker: create a message.
                const info: MessageInfo = {
                  id: key,
                  sessionID: sid,
                  role: readString(part.role as JsonValue) || 'assistant',
                  runId,
                  ...(typeof part.message_id === 'number' ? { messageId: part.message_id } : {}),
                  time: { created: readNumber(part.created_at_ms) ?? Date.now() },
                }

                const entry = upsertMessageEntryIn(list, info)
                const partOut = normalizeAgenaPart(String(partId), sid, key, part as JsonValue)
                if (partOut) entry.parts.push(partOut)
              }
            }
            // Text tokens change content, not execution/interaction state.
            if (!props.resource_revisions && (part.message_boundary === true || kind === 'tool_call'))
              scheduleSessionStatusRefresh(sid)
          }
        }
      } else if (sid && changeKind === 'part_removed') {
        const removedPartId = readNumber(props.part_id)
        if (removedPartId != null) {
          transcriptCache.removePart(sid, String(removedPartId))
          let removed = removedParts.get(sid)
          if (!removed) removedParts.set(sid, (removed = new Set()))
          removed.add(String(removedPartId))
          if (!props.resource_revisions) {
            scheduleSessionStatusRefresh(sid)
            scheduleSessionsRefresh()
          }
          const list = messagesBySession.value[sid]
          if (Array.isArray(list)) {
            const idx = list.findIndex((m) => Number(m.info.runId) === removedPartId)
            if (idx >= 0) {
              const removedMessage = list[idx]
              for (const part of removedMessage.parts) transcriptCache.removePart(sid, part.id)
              list.splice(idx, 1)
              decrementUserMessageCount(sid, removedMessage)
              return
            }
            // Remove a part within a message.
            for (const entry of list) {
              const pidx = (entry.parts || []).findIndex((p) => String(p.id) === String(removedPartId))
              if (pidx >= 0) {
                entry.parts.splice(pidx, 1)
                return
              }
            }
          }
        }
      } else if (sid && changeKind === 'session_meta_updated') {
        const title = readString(props.title as JsonValue)
        const favorite = typeof props.favorite === 'boolean' ? props.favorite : undefined
        const pinned = typeof props.pinned === 'boolean' ? props.pinned : undefined
        const updatedAtMs = readNumber(props.updated_at_ms)
        const version = readNumber(props.version)
        const current = getSessionById(sid)
        if (title || current) {
          upsertSessionCache({
            id: sid,
            ...(version !== undefined ? { version } : {}),
            ...(title ? { title } : {}),
            ...(favorite !== undefined ? { favorite } : {}),
            ...(pinned !== undefined ? { pinned } : {}),
            ...(typeof updatedAtMs === 'number' && Number.isFinite(updatedAtMs) && Math.abs(updatedAtMs) <= 8.64e15
              ? { updated_at: new Date(updatedAtMs).toISOString() }
              : {}),
          })
        }
        if (!props.resource_revisions) {
          scheduleSessionsRefresh(600)
          scheduleSessionStatusRefresh(sid)
        }
      }
      return
    }

    if (t === 'runtime_signal') {
      const signalSession = sid || (props.session_id != null ? String(props.session_id) : '')
      const signalKind = readString(props.kind as JsonValue)
      if (!props.resource_revisions && signalSession && signalKind !== 'activity') {
        scheduleSessionStatusRefresh(signalSession)
      }
      return
    }

    if (t === 'lagged') {
      reconcileLiveState()
      return
    }
  }

  return {
    sessions,
    sessionsLoading,
    sessionsError,
    selectedSessionId,
    selectedSession,
    selectedSessionState,
    selectedSessionDirectory,
    messages,
    messagesLoading,
    messagesError,
    transcriptPartPageSize,
    foldLoadingByKey,
    foldErrorByKey,
    historyErrorBySession,
    selectedAttention,
    selectedSessionRunConfig,
    selectedSessionUsage,
    selectedSessionExecution,
    getSessionExecution,
    refreshExecutionStatus,
    setSessionSelection,
    sessionRunConfigBySession,
    attentionBySession,
    refreshSessions,
    selectSession,
    hydrateSession,
    refreshMessages,
    loadOlderMessages,
    loadFoldedActivity,
    setTranscriptPartPageSize,
    clearTranscriptCache,
    selectedHistory,
    createSession,
    deleteSession,
    renameSession,
    updateSessionMetadata,
    abortSession,
    sessionIsBusy,
    editQueuedMessage,
    deleteQueuedMessage,
    steerQueuedMessage,
    updateMessageQueue,
    sendText,
    sendMessage,
    steerMessage,
    hasMcpAppContext,
    setMcpAppContext,
    continueSession,
    setSessionPermission,
    setSessionPermissionProfile,
    uploadWorkspaceAttachment,
    resolveSessionWorkspace,
    compactSession,
    clearSession,
    forkSession,
    replyPermission,
    replyQuestion,
    rejectQuestion,
    getSessionById,
    getMessagesForSession,
    getSessionDirectory,
    getSessionState,
    getSessionHistory,
    getSessionAttention,
    getInteractionDraft,
    getPendingInteraction,
    getBrowserTakeoverRequestId,
    hasInteractionSnapshot,
    getSessionRunConfig,
    selectedSessionCreatedMs,
    getSessionUsage,
    cacheSessions,
    cacheSessionMetadata,
    getComposerDraft,
    setComposerDraft,
    revertToMessage,
    applyEvent,
    retainSession,
    reconcileLiveState,
  }
})

type ChatStore = ReturnType<typeof useChatStoreDefinition>

function scopedChat(store: ChatStore, pane: WorkspacePaneContext): ChatStore {
  // Different consumers of the same pane share selection ownership. A late
  // hydration may fill its own session cache, but cannot navigate the pane.
  const beginSelection = createLatestRequestGuard(() => pane.windowId.value, pane)
  const ui = useUiStore()
  function selectedSessionId(): string | null {
    const id = readSessionIdFromQuery(pane.route.value.query)
    return (pane.route.value.path === '/acp') === isAcpSessionId(id) ? id || null : null
  }

  async function selectSession(id: string | null) {
    const sid = String(id || '').trim()
    const ownsSelection = beginSelection()
    // Scoped routes are shallow reactive objects mutated in place by the pane.
    // Snapshot values, and also check the intended tab route while its lazy load
    // is pending. Object identity alone cannot establish navigation ownership.
    const initialPath = pane.route.value.path
    const initialSession = readSessionIdFromQuery(pane.route.value.query) || ''
    const destination = isAcpSessionId(sid) || (!sid && initialPath === '/acp') ? '/acp' : '/chat'
    const matches = (path: string, session: string) =>
      (path === initialPath && session === initialSession) || (path === destination && session === sid)
    const isCurrent = () => {
      if (!ownsSelection() || !matches(pane.route.value.path, readSessionIdFromQuery(pane.route.value.query) || ''))
        return false
      const target = ui.getWorkspaceWindowById(pane.windowId.value)
      return !target || matches(target.routePath, target.routeQuery.sessionId || '')
    }
    if (sid) await store.hydrateSession(sid, { windowId: pane.windowId.value, isCurrent })
    if (!isCurrent()) return

    const query: Record<string, string> = {}
    for (const [rawKey, rawValue] of Object.entries(pane.route.value.query || {})) {
      const key = String(rawKey || '').trim()
      if (!key || ['sessionId', 'windowId', 'agenaEmbed'].includes(key)) continue
      const value = Array.isArray(rawValue)
        ? String(rawValue.find((item) => String(item || '').trim()) || '').trim()
        : String(rawValue || '').trim()
      if (value) query[key] = value
    }
    if (sid) query.sessionId = sid

    await pane.navigate(
      {
        path: destination,
        query,
        hash: pane.route.value.hash,
      },
      true,
    )
  }

  const paneMessages = computed(() => store.getMessagesForSession(selectedSessionId()))
  return new Proxy(store, {
    get(target, property, receiver) {
      const sid = selectedSessionId()
      if (property === 'selectedSessionId') return sid
      if (property === 'selectedSession') return target.getSessionById(sid)
      if (property === 'selectedSessionState') return target.getSessionById(sid)?.state || { kind: 'ready', data: {} }
      if (property === 'selectedSessionDirectory') return target.getSessionDirectory(sid)
      if (property === 'messages') return paneMessages.value
      if (property === 'messagesLoading') return sid === target.selectedSessionId ? target.messagesLoading : false
      if (property === 'messagesError') return sid === target.selectedSessionId ? target.messagesError : null
      if (property === 'selectedHistory') return target.getSessionHistory(sid)
      if (property === 'selectedAttention') return target.getSessionAttention(sid)
      if (property === 'selectedSessionRunConfig') return target.getSessionRunConfig(sid)
      if (property === 'selectedSessionCreatedMs') return sessionCreatedMs(target.getSessionById(sid))
      if (property === 'selectedSessionUsage') return target.getSessionUsage(sid)
      if (property === 'selectedSessionExecution') return target.getSessionExecution(sid)
      if (property === 'selectSession') return selectSession
      if (property === 'createSession') {
        return async (...args: Parameters<ChatStore['createSession']>) => {
          const created = await target.createSession(...args)
          if (created?.id) await selectSession(created.id)
          return created
        }
      }
      if (property === 'deleteSession') {
        return async (...args: Parameters<ChatStore['deleteSession']>) => {
          const deletedId = String(args[0] || '').trim()
          const result = await target.deleteSession(...args)
          if (deletedId && deletedId === selectedSessionId()) await selectSession(null)
          return result
        }
      }
      return Reflect.get(target, property, receiver)
    },
  })
}

export const useChatStore = Object.assign(
  (...args: Parameters<typeof useChatStoreDefinition>) => {
    const store = useChatStoreDefinition(...args)
    const pane = useWorkspacePaneContext()
    return pane ? scopedChat(store, pane) : store
  },
  { $id: useChatStoreDefinition.$id },
) as typeof useChatStoreDefinition

/**
 * The raw store, without the pane-scoped view.  Singleton store setups (for
 * example the directory-session sidebar store) must use this one: a Pinia store
 * is created once, so a scoped proxy captured there would freeze one pane's
 * window scope into every consumer afterwards.
 */
export function useChatStoreUnscoped(...args: Parameters<typeof useChatStoreDefinition>): ChatStore {
  return useChatStoreDefinition(...args)
}
