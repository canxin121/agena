<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { RiCheckLine, RiFileCopyLine, RiRefreshLine, RiRouteLine, RiShieldUserLine } from '@remixicon/vue'

import AcpInstallGuideCard from '@/components/acp/AcpInstallGuideCard.vue'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import SettingsCard from './SettingsCard.vue'
import {
  getExternalAgentProvidersByAgent,
  manageExternalAgentAuthByAgent,
  type ExternalAgentAuth,
  type ExternalAgentAuthAction,
  type ExternalAgentProviders,
} from '@/features/sessions/api/nativeAgentSessions'
import { formatAcpCommandPreview } from '@/lib/acpAgentsConfig'
import { inferAcpAgentIdFromError, isMissingAcpCommandError } from '@/lib/acpInstallGuide'
import { isAcpSessionId, sessionApiPath } from '@/lib/acpSession'
import { apiJson } from '@/lib/api'
import { copyTextToClipboard } from '@/lib/clipboard'
import { useChatStoreUnscoped } from '@/stores/chat'
import { useToastsStore } from '@/stores/toasts'
import { useUiStore } from '@/stores/ui'
import type { ExternalAgent } from '@/types/chat'

const props = defineProps<{
  agentId: ExternalAgent
  agentName: string
  command?: string
}>()

const emit = defineEmits<{
  (event: 'recheck'): void
}>()

const { t } = useI18n()
const ui = useUiStore()
const chat = useChatStoreUnscoped()
const toasts = useToastsStore()

const authBusy = ref(false)
const authError = ref('')
const auth = ref<ExternalAgentAuth | null>(null)

const providersBusy = ref(false)
const providersError = ref('')
const providers = ref<ExternalAgentProviders | null>(null)

const copiedCommand = ref('')
let copyTimer: number | undefined
let authController: AbortController | null = null
let providersController: AbortController | null = null
let generation = 0
let disposed = false

const activeSessionIdForAgent = computed(() => {
  for (const win of ui.workspaceWindows) {
    if (win.mainTab !== 'acp') continue
    const sid = String(win.routeQuery?.sessionId || '').trim()
    if (!isAcpSessionId(sid)) continue
    const sess = chat.getSessionById(sid)
    if (sess?.external_agent === props.agentId) return sid
  }
  return ''
})

const resolvedAgentId = computed(() => props.agentId || inferAcpAgentIdFromError(authError.value) || 'custom')
const showAuthInstallGuide = computed(() => Boolean(authError.value) && isMissingAcpCommandError(authError.value))

const authStateLabel = computed(() => {
  switch (auth.value?.state) {
    case 'authenticated':
      return String(t('chat.composer.picker.agentSignedIn'))
    case 'unauthenticated':
      return String(t('chat.composer.picker.agentSignInRequired'))
    case 'not_required':
      return String(t('chat.composer.picker.agentSignInNotRequired'))
    default:
      return String(t('chat.composer.picker.agentStatusUnavailable'))
  }
})

const authDotClass = computed(() => {
  const state = auth.value?.state
  if (state === 'authenticated') return 'bg-emerald-500'
  if (state === 'unauthenticated') return 'bg-amber-500'
  return 'bg-muted-foreground/40'
})

const agentLoginMethods = computed(() => (auth.value?.methods ?? []).filter((method) => method.type === 'agent'))
const terminalLoginMethods = computed(() => (auth.value?.methods ?? []).filter((method) => method.type === 'terminal'))

const fallbackTerminalCommand = computed(() => {
  if (activeSessionIdForAgent.value) {
    return `agena sessions agent-auth ${activeSessionIdForAgent.value} --terminal`
  }
  if (props.agentId === 'claude-code') return 'claude'
  if (props.agentId === 'antigravity') {
    const cmd = props.command?.trim() || 'agy'
    return `${cmd} acp --login`
  }
  return ''
})

function terminalMethodCommand(method: { id: string; args?: string[] }): string {
  if (activeSessionIdForAgent.value) {
    return `agena sessions agent-auth ${activeSessionIdForAgent.value} --terminal --login ${method.id}`
  }
  const cmd = auth.value?.command || props.command || ''
  if (!cmd) return ''
  return formatAcpCommandPreview(cmd, [...(auth.value?.base_args ?? []), ...(method.args ?? [])])
}

const routedProviderCount = computed(
  () => providers.value?.providers.filter((provider) => provider.current !== null).length ?? 0,
)

async function runAuth(action: ExternalAgentAuthAction = { action: 'inspect', terminal: false }) {
  if (authBusy.value || !props.agentId) return
  const token = generation
  authController?.abort()
  const controller = new AbortController()
  authController = controller
  authBusy.value = true
  authError.value = ''
  try {
    let result: ExternalAgentAuth
    if (action.action === 'login' && activeSessionIdForAgent.value) {
      result = await apiJson<ExternalAgentAuth>(`${sessionApiPath(activeSessionIdForAgent.value)}/agent-auth`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(action),
        signal: controller.signal,
      })
    } else {
      result = await manageExternalAgentAuthByAgent(props.agentId, action, controller.signal)
    }
    if (!disposed && token === generation && !controller.signal.aborted) {
      auth.value = result
    }
  } catch (reason) {
    if (!disposed && token === generation && !controller.signal.aborted) {
      authError.value = reason instanceof Error ? reason.message : String(reason)
    }
  } finally {
    if (authController === controller) authController = null
    if (!disposed && token === generation) authBusy.value = false
  }
}

async function loadProviders() {
  if (providersBusy.value || !props.agentId) return
  const token = generation
  providersController?.abort()
  const controller = new AbortController()
  providersController = controller
  providersBusy.value = true
  providersError.value = ''
  try {
    const result = await getExternalAgentProvidersByAgent(props.agentId, controller.signal)
    if (!disposed && token === generation && !controller.signal.aborted) {
      providers.value = result
    }
  } catch (reason) {
    if (!disposed && token === generation && !controller.signal.aborted) {
      providersError.value = reason instanceof Error ? reason.message : String(reason)
    }
  } finally {
    if (providersController === controller) providersController = null
    if (!disposed && token === generation) providersBusy.value = false
  }
}

async function copyCommand(command: string) {
  if (!command) return
  const ok = await copyTextToClipboard(command)
  if (!ok) return
  copiedCommand.value = command
  toasts.push('success', String(t('common.copied')))
  window.clearTimeout(copyTimer)
  copyTimer = window.setTimeout(() => {
    if (copiedCommand.value === command) copiedCommand.value = ''
  }, 1800)
}

function recheckAndRefresh() {
  emit('recheck')
  void runAuth({ action: 'inspect', terminal: false })
  void loadProviders()
}

watch(
  () => props.agentId,
  () => {
    generation++
    authController?.abort()
    providersController?.abort()
    authController = null
    providersController = null
    authBusy.value = false
    providersBusy.value = false
    auth.value = null
    authError.value = ''
    providers.value = null
    providersError.value = ''
    void runAuth({ action: 'inspect', terminal: false })
    void loadProviders()
  },
  { immediate: true },
)

onBeforeUnmount(() => {
  disposed = true
  authController?.abort()
  providersController?.abort()
  window.clearTimeout(copyTimer)
})
</script>

<template>
  <div class="settings-stack">
    <SettingsCard
      :title="t('chat.composer.picker.agentAccount')"
      :description="t('settings.acpAgents.accountDescription')"
      :icon="RiShieldUserLine"
      heading="h3"
    >
      <template #actions>
        <IconButton
          size="sm"
          variant="ghost"
          :disabled="authBusy"
          :tooltip="t('common.refresh')"
          :aria-label="t('common.refresh')"
          @click="runAuth({ action: 'inspect', terminal: false })"
        >
          <RiRefreshLine class="h-4 w-4" :class="authBusy ? 'animate-spin' : ''" />
        </IconButton>
      </template>

      <div class="grid gap-2.5 text-xs" :aria-busy="authBusy">
        <AcpInstallGuideCard
          v-if="showAuthInstallGuide"
          compact
          :agent-id="resolvedAgentId"
          :agent-name="agentName"
          :command="command"
          :raw-error="authError"
          :show-configure="false"
          :show-retry="true"
          :retrying="authBusy"
          @retry="recheckAndRefresh"
        />

        <p
          v-else-if="authError"
          role="alert"
          class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
        >
          {{ authError }}
        </p>

        <div class="space-y-1.5 rounded-md border border-border/60 bg-muted/20 px-3 py-2">
          <p class="flex items-center gap-1.5 font-medium text-foreground">
            <span class="h-1.5 w-1.5 shrink-0 rounded-full" :class="authDotClass" aria-hidden="true" />
            <span>{{ authBusy && !auth ? t('chat.composer.status.loading') : authStateLabel }}</span>
          </p>
          <div
            v-for="(account, index) in auth?.accounts ?? []"
            :key="index"
            class="break-words text-[11px] text-muted-foreground"
          >
            <p class="flex flex-wrap items-center gap-1.5 text-foreground">
              <span>{{
                [account.label, account.name, account.email, account.organization].filter(Boolean).join(' · ')
              }}</span>
              <span
                v-if="account.active"
                class="rounded-full border border-emerald-500/30 bg-emerald-500/15 px-1.5 py-0.2 text-[10px] font-medium text-emerald-700 dark:text-emerald-300"
              >
                {{ t('chat.composer.picker.agentAccountActive') }}
              </span>
            </p>
            <p v-if="account.description">{{ account.description }}</p>
          </div>
        </div>

        <template v-if="auth">
          <div v-if="agentLoginMethods.length || auth.logout_supported" class="flex flex-wrap gap-2">
            <Button
              v-for="method in agentLoginMethods"
              :key="method.id"
              size="sm"
              variant="outline"
              :disabled="authBusy"
              :title="method.description"
              @click="runAuth({ action: 'login', method_id: method.id })"
            >
              {{ method.name }}
            </Button>
            <Button
              v-if="auth.logout_supported"
              size="sm"
              variant="ghost"
              class="text-destructive hover:bg-destructive/10 hover:text-destructive"
              :disabled="authBusy"
              @click="runAuth({ action: 'logout' })"
            >
              {{ t('chat.composer.picker.agentSignOut') }}
            </Button>
          </div>

          <div
            v-if="terminalLoginMethods.length || fallbackTerminalCommand"
            class="space-y-1.5 rounded-md border border-border/60 bg-muted/20 px-3 py-2"
          >
            <p class="text-[11px] text-muted-foreground">{{ t('chat.composer.picker.agentTerminalSignIn') }}</p>
            <div v-if="terminalLoginMethods.length" class="space-y-1.5">
              <div v-for="method in terminalLoginMethods" :key="method.id" class="space-y-1">
                <p class="text-[11px] font-medium text-foreground">
                  {{ method.name }}
                  <span v-if="method.description" class="font-normal text-muted-foreground">
                    · {{ method.description }}
                  </span>
                </p>
                <div
                  v-if="terminalMethodCommand(method)"
                  class="flex items-center gap-1 rounded border border-border/70 bg-background px-2 py-1"
                >
                  <code class="min-w-0 flex-1 select-all break-all font-mono text-[11px]">
                    {{ terminalMethodCommand(method) }}
                  </code>
                  <IconButton
                    size="sm"
                    variant="ghost"
                    class="h-6 w-6 shrink-0"
                    :tooltip="t('common.copy')"
                    :aria-label="t('common.copy')"
                    @click="copyCommand(terminalMethodCommand(method))"
                  >
                    <RiCheckLine
                      v-if="copiedCommand === terminalMethodCommand(method)"
                      class="h-3.5 w-3.5 text-emerald-500"
                    />
                    <RiFileCopyLine v-else class="h-3.5 w-3.5" />
                  </IconButton>
                </div>
              </div>
            </div>
            <div
              v-else-if="fallbackTerminalCommand"
              class="flex items-center gap-1 rounded border border-border/70 bg-background px-2 py-1"
            >
              <code class="min-w-0 flex-1 select-all break-all font-mono text-[11px]">{{
                fallbackTerminalCommand
              }}</code>
              <IconButton
                size="sm"
                variant="ghost"
                class="h-6 w-6 shrink-0"
                :tooltip="t('common.copy')"
                :aria-label="t('common.copy')"
                @click="copyCommand(fallbackTerminalCommand)"
              >
                <RiCheckLine v-if="copiedCommand === fallbackTerminalCommand" class="h-3.5 w-3.5 text-emerald-500" />
                <RiFileCopyLine v-else class="h-3.5 w-3.5" />
              </IconButton>
            </div>
          </div>
        </template>
      </div>
    </SettingsCard>

    <SettingsCard
      :title="t('chat.composer.picker.agentProviders')"
      :description="t('settings.acpAgents.providersDescription')"
      :icon="RiRouteLine"
      :count="providers?.supported && routedProviderCount > 0 ? routedProviderCount : undefined"
      heading="h3"
    >
      <template #actions>
        <IconButton
          size="sm"
          variant="ghost"
          :disabled="providersBusy"
          :tooltip="t('common.refresh')"
          :aria-label="t('common.refresh')"
          @click="loadProviders"
        >
          <RiRefreshLine class="h-4 w-4" :class="providersBusy ? 'animate-spin' : ''" />
        </IconButton>
      </template>

      <div class="grid gap-2 text-xs" :aria-busy="providersBusy">
        <p
          v-if="providersError"
          role="alert"
          class="whitespace-pre-wrap break-words rounded-md border border-destructive/30 bg-destructive/10 px-2.5 py-2 text-destructive"
        >
          {{ providersError }}
        </p>
        <p v-else-if="providersBusy && !providers" role="status" class="text-muted-foreground">
          {{ t('chat.composer.status.loading') }}
        </p>
        <template v-else-if="providers">
          <p v-if="!providers.supported" class="text-muted-foreground">
            {{ t('chat.composer.picker.agentProvidersUnsupported') }}
          </p>
          <p v-else-if="!providers.providers.length" class="text-muted-foreground">
            {{ t('chat.composer.picker.agentProvidersEmpty') }}
          </p>
          <ul v-else class="grid gap-2">
            <li
              v-for="provider in providers.providers"
              :key="provider.provider_id"
              class="space-y-1 rounded-md border border-border/70 bg-muted/20 p-2.5"
            >
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="break-words font-medium text-foreground">{{ provider.provider_id }}</span>
                <span
                  v-if="provider.required"
                  class="rounded-full border border-border/70 bg-background px-1.5 py-0.2 text-[10px] text-muted-foreground"
                >
                  {{ t('chat.composer.picker.agentProviderRequired') }}
                </span>
              </div>
              <div v-if="provider.supported.length" class="flex flex-wrap gap-1">
                <span
                  v-for="apiType in provider.supported"
                  :key="apiType"
                  class="rounded bg-muted/70 px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground"
                >
                  {{ apiType }}
                </span>
              </div>
              <p class="break-all font-mono text-[11px] text-muted-foreground">
                {{
                  provider.current
                    ? `${provider.current.api_type} · ${provider.current.base_url}`
                    : t('chat.composer.picker.agentProviderUnconfigured')
                }}
              </p>
            </li>
          </ul>
        </template>
      </div>
    </SettingsCard>
  </div>
</template>
