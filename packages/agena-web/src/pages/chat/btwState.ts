import { onScopeDispose, reactive } from 'vue'
import type { BtwSessionResource } from './btwRequest'

export type BtwSessionDeps = {
  createSession: (parentSessionId: string, title?: string) => Promise<BtwSessionResource>
  disposeSession: (childSessionId: string) => Promise<void>
  retainSession: (childSessionId: string) => () => void
  refreshMessages: (childSessionId: string) => Promise<void>
  sendMessage: (childSessionId: string, text: string) => Promise<void>
  abortSession: (childSessionId: string) => Promise<void>
  clearTranscriptCache: (childSessionId: string) => void
}

export type BtwConversation = {
  parentSessionId: string
  childSessionId: string | null
  forkHeadPartId: string | null
  expanded: boolean
  showInheritedContext: boolean
  creating: boolean
  submitting: boolean
  draft: string
  error: string
  focusRequest: number
}

export function useBtw(deps: BtwSessionDeps) {
  const sessions = reactive(new Map<string, BtwConversation>())
  const releases = new Map<string, () => void>()
  const creatingPromises = new Map<string, Promise<string>>()

  function ensure(parentSessionId: string): BtwConversation {
    let state = sessions.get(parentSessionId)
    if (!state) {
      state = reactive<BtwConversation>({
        parentSessionId,
        childSessionId: null,
        forkHeadPartId: null,
        expanded: true,
        showInheritedContext: false,
        creating: false,
        submitting: false,
        draft: '',
        error: '',
        focusRequest: 0,
      })
      sessions.set(parentSessionId, state)
    }
    return state
  }

  function restoreDraft(state: BtwConversation, text: string) {
    state.draft = state.draft && state.draft !== text ? `${text}\n\n${state.draft}` : text
  }

  function releaseAndDisposeChild(parentSessionId: string, childSessionId: string | null) {
    const release = releases.get(parentSessionId)
    if (release) {
      releases.delete(parentSessionId)
      release()
    }
    if (childSessionId) {
      deps.clearTranscriptCache(childSessionId)
      void deps.disposeSession(childSessionId).catch(() => {})
    }
  }

  async function ensureChildSession(parentSessionId: string, initialTitle?: string): Promise<string> {
    const state = ensure(parentSessionId)
    if (state.childSessionId) return state.childSessionId
    const inflight = creatingPromises.get(parentSessionId)
    if (inflight) return inflight

    state.creating = true
    const promise = (async () => {
      const resource = await deps.createSession(parentSessionId, initialTitle)
      const childId = String(resource.session_id)
      // If the user closed or reset BTW while the fork was in flight, dispose the orphaned child.
      if (sessions.get(parentSessionId) !== state) {
        void deps.disposeSession(childId).catch(() => {})
        throw new Error('BTW session closed before initialization completed')
      }
      state.childSessionId = childId
      state.forkHeadPartId = resource.fork_head_part_id != null ? String(resource.fork_head_part_id) : null
      releases.get(parentSessionId)?.()
      releases.set(parentSessionId, deps.retainSession(childId))
      void deps.refreshMessages(childId).catch(() => {})
      return childId
    })()

    creatingPromises.set(parentSessionId, promise)
    try {
      return await promise
    } finally {
      if (creatingPromises.get(parentSessionId) === promise) {
        creatingPromises.delete(parentSessionId)
      }
      if (sessions.get(parentSessionId) === state) {
        state.creating = false
      }
    }
  }

  function open(parentSessionId: string, question = '') {
    const state = ensure(parentSessionId)
    state.expanded = true
    if (question.trim()) {
      state.draft = question
      void submit(parentSessionId)
    } else {
      state.focusRequest++
    }
  }

  function minimize(parentSessionId: string) {
    const state = sessions.get(parentSessionId)
    if (state) state.expanded = false
  }

  function toggleInheritedContext(parentSessionId: string) {
    const state = sessions.get(parentSessionId)
    if (!state) return
    state.showInheritedContext = !state.showInheritedContext
    if (state.showInheritedContext && state.childSessionId) {
      void deps.refreshMessages(state.childSessionId).catch(() => {})
    }
  }

  async function submit(parentSessionId: string) {
    const state = sessions.get(parentSessionId)
    const question = state?.draft.trim()
    if (!state || !question || state.creating || state.submitting) return

    state.draft = ''
    state.expanded = true
    state.error = ''
    state.submitting = true
    try {
      const childId = await ensureChildSession(parentSessionId, question.slice(0, 60))
      if (sessions.get(parentSessionId) !== state || state.childSessionId !== childId) return
      await deps.sendMessage(childId, question)
    } catch (reason) {
      if (sessions.get(parentSessionId) === state) {
        state.error = reason instanceof Error ? reason.message : String(reason)
        restoreDraft(state, question)
      }
    } finally {
      if (sessions.get(parentSessionId) === state) {
        state.submitting = false
      }
    }
  }

  function stop(parentSessionId: string) {
    const state = sessions.get(parentSessionId)
    if (!state?.childSessionId) return
    void deps.abortSession(state.childSessionId).catch(() => {})
  }

  function reset(parentSessionId: string) {
    const prev = sessions.get(parentSessionId)
    if (!prev) return
    const oldChildId = prev.childSessionId
    creatingPromises.delete(parentSessionId)
    releaseAndDisposeChild(parentSessionId, oldChildId)
    // Replace the state object so any in-flight fork from the previous session detects invalidation.
    const next = reactive<BtwConversation>({
      parentSessionId,
      childSessionId: null,
      forkHeadPartId: null,
      expanded: true,
      showInheritedContext: false,
      creating: false,
      submitting: false,
      draft: prev.draft,
      error: '',
      focusRequest: prev.focusRequest + 1,
    })
    sessions.set(parentSessionId, next)
  }

  function clear(parentSessionId: string) {
    const state = sessions.get(parentSessionId)
    creatingPromises.delete(parentSessionId)
    sessions.delete(parentSessionId)
    releaseAndDisposeChild(parentSessionId, state?.childSessionId ?? null)
  }

  onScopeDispose(() => {
    for (const [parentId, state] of sessions.entries()) {
      releaseAndDisposeChild(parentId, state.childSessionId)
    }
    creatingPromises.clear()
    sessions.clear()
  })

  return {
    sessions,
    open,
    minimize,
    toggleInheritedContext,
    submit,
    stop,
    reset,
    clear,
  }
}
