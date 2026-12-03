import { computed, onScopeDispose, ref, shallowRef, watch, type Ref } from 'vue'
import { settingsText as st } from '@/i18n/settingsText'
import { ApiError, apiJson, apiResponse } from '@/lib/api'
import {
  advanceAuthFlow,
  authFlowIsActive,
  browserAuthContinuation,
  nextAuthPoll,
  providerAuthPath,
  settingsFormDefaults,
  settingsFormValues,
  type AuthFlowContinueRequest,
  type AuthFlowResponse,
  type AuthFlowStartRequest,
  type AuthFlowState,
  type AuthValues,
  type CompletedAuthStep,
  type ProviderAuthCredentialResource,
} from './providerAuthStudio'

const flowsPath = `${providerAuthPath}/flows`
const flowPath = (id: string) => `${flowsPath}/${encodeURIComponent(id)}`
const cancelFlow = async (id: string) => {
  await apiResponse(flowPath(id), { method: 'DELETE' })
}

export function useProviderAuthFlow(options: {
  visible: Readonly<Ref<boolean>>
  onCompleted: (methodId: string, step: CompletedAuthStep, credential?: ProviderAuthCredentialResource) => void
}) {
  const flow = shallowRef<AuthFlowState | null>(null)
  const active = computed(() => authFlowIsActive(flow.value))
  const busy = ref(false)
  const error = ref('')
  const promptValues = ref<AuthValues>({})
  const callbackInput = ref('')
  let generation = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  let pollFailures = 0
  let retryAt = 0

  function clearPoll() {
    clearTimeout(timer)
    timer = undefined
  }

  async function reset(reportError = false) {
    const previous = flow.value
    const current = ++generation
    clearPoll()
    flow.value = null
    busy.value = false
    error.value = ''
    promptValues.value = {}
    callbackInput.value = ''
    pollFailures = 0
    retryAt = 0
    if (!previous || !authFlowIsActive(previous)) return
    try {
      await cancelFlow(previous.id)
    } catch (reason) {
      if (reportError && current === generation) error.value = reason instanceof Error ? reason.message : String(reason)
    }
  }

  function fail(previous: AuthFlowState, message: string) {
    flow.value = advanceAuthFlow(
      previous,
      {
        flow_id: previous.id,
        method_id: previous.methodId,
        step: { kind: 'failed', message, retryable: true },
      },
      Date.now(),
    )
    error.value = ''
    void cancelFlow(previous.id).catch(() => {})
  }

  function schedulePoll() {
    clearPoll()
    const current = flow.value
    if (!options.visible.value || busy.value || !current) return
    const next = nextAuthPoll(current, retryAt)
    if (!next) return
    timer = setTimeout(
      () => {
        const now = Date.now()
        if (now < next.at) {
          schedulePoll()
        } else if (next.expire || (current.expiresAt !== null && now >= current.expiresAt)) {
          fail(current, st('Device code expired. Start sign-in again.'))
        } else {
          void continueFlow({ poll: true })
        }
      },
      Math.min(2_147_483_647, Math.max(0, next.at - Date.now())),
    )
  }

  async function send(
    path: string,
    methodId: string,
    body: AuthFlowStartRequest | AuthFlowContinueRequest,
    previous: AuthFlowState | null,
  ) {
    const current = ++generation
    clearPoll()
    busy.value = true
    error.value = ''
    try {
      const response = await apiJson<AuthFlowResponse>(path, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(60_000),
      })
      const next = advanceAuthFlow(previous, response, Date.now())
      if (current !== generation) {
        // A start response can arrive after the editor that initiated it was closed.
        if (!previous && authFlowIsActive(next)) void cancelFlow(next.id).catch(() => {})
        return
      }
      if (next.methodId !== methodId || (previous && next.id !== previous.id)) {
        if (!previous && authFlowIsActive(next)) void cancelFlow(next.id).catch(() => {})
        throw new Error(st('No matching sign-in request was found. Start sign-in again.'))
      }
      flow.value = next
      pollFailures = 0
      retryAt = 0
      callbackInput.value = ''
      const { step } = next
      promptValues.value = step.kind === 'prompt_form' ? settingsFormDefaults(step.schema) : {}
      if (step.kind === 'completed') options.onCompleted(methodId, step, response.credential)
    } catch (reason) {
      if (current !== generation) return
      const message = reason instanceof Error ? reason.message : String(reason)
      if (previous && 'poll' in body && body.poll) {
        if (reason instanceof ApiError && reason.status < 500 && ![408, 429].includes(reason.status)) {
          fail(previous, message)
          return
        }
        retryAt = Date.now() + Math.min(60_000, 5000 * 2 ** pollFailures++)
      }
      error.value = message
    } finally {
      if (current === generation) {
        busy.value = false
        schedulePoll()
      }
    }
  }

  function start(request: AuthFlowStartRequest) {
    if (busy.value || active.value) return
    flow.value = null
    return send(`${flowsPath}/start`, request.method_id, request, null)
  }

  function continueFlow(request: AuthFlowContinueRequest) {
    const previous = flow.value
    if (!previous || busy.value || !active.value) return
    return send(`${flowPath(previous.id)}/continue`, previous.methodId, request, previous)
  }

  function submitPrompt() {
    const step = flow.value?.step
    if (step?.kind === 'prompt_form')
      return continueFlow({ form_values: settingsFormValues(step.schema, promptValues.value) })
  }

  function submitCallback() {
    const browser = flow.value?.browser
    if (!browser) return
    const continuation = browserAuthContinuation(browser, callbackInput.value)
    if (continuation) return continueFlow(continuation)
  }

  watch(options.visible, schedulePoll, { flush: 'sync' })
  onScopeDispose(() => void reset())

  return { flow, active, busy, error, promptValues, callbackInput, reset, start, submitPrompt, submitCallback }
}
