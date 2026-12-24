<script setup lang="ts">
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { computed, onMounted, ref } from 'vue'
import {
  RiCheckLine,
  RiFileCopyLine,
  RiFileTextLine,
  RiPlugLine,
  RiRefreshLine,
  RiServerLine,
  RiShieldKeyholeLine,
} from '@remixicon/vue'

import SettingsSaveBar from '@/components/settings/SettingsSaveBar.vue'
import PermissionStudioPanel from './PermissionStudioPanel.vue'
import PromptReferenceList from './PromptReferenceList.vue'
import { readBuiltinPrompts, reusableBuiltinPrompts } from './promptCatalog'
import SettingsCard from './SettingsCard.vue'
import SettingsToggle from './SettingsToggle.vue'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Input from '@/components/ui/Input.vue'
import { apiJson } from '@/lib/api'
import type { PermissionConfig } from '@/lib/permissionConfig'
import {
  normalizePromptFragment,
  normalizePromptLayer,
  normalizePromptScopeConfig,
  promptLayerHasErrors,
  validatePromptLayer,
  type BuiltinPrompt,
  type PromptLayer,
} from '@/lib/promptLayers'
import { availableSavedPrompts } from '@/lib/promptLibrary'
import { readRuntimeSettingSources, type RuntimeSettingsReadBundle } from '@/lib/runtimeSettings'
import { settingsText as st } from '@/i18n/settingsText'

type McpOAuthStatus = {
  warnings: string[]
}

type McpServerPluginControl = {
  pluginId: string
  displayName?: string | null
  summary?: string | null
  defaultEnabled: boolean
  enabled: boolean
  toolCount: number
  exposedToolCount: number
}

type McpServerPermissionConfig = {
  unrestricted: boolean
  sandboxEnabled: boolean
  permission: PermissionConfig
}

type McpServerControl = {
  enabled: boolean
  advertiseReadOnly?: boolean
  serverUrl: string | null
  resourceUrl: string
  ready: boolean
  warnings: string[]
  plugins?: McpServerPluginControl[]
  permissions?: McpServerPermissionConfig
  prompts?: PromptLayer
  resolvedInstructions?: string | null
  oauth: McpOAuthStatus
}

const DEFAULT_MCP_INLINE_ID = 'mcp-instructions'

const loading = ref(false)
const saving = ref(false)
const error = ref('')
const control = ref<McpServerControl | null>(null)
const enabled = ref(false)
const advertiseReadOnly = ref(false)
const serverUrl = ref('')
const pluginDraft = ref<Record<string, boolean>>({})
const unrestricted = ref(true)
const sandboxEnabled = ref(false)
const permissionDraft = ref<PermissionConfig>({})
const promptJson = ref(JSON.stringify(normalizePromptLayer(null), null, 2))
const promptSources = ref<RuntimeSettingsReadBundle | null>(null)
const promptCatalog = ref<BuiltinPrompt[]>([])
const copiedEndpoint = ref('')

function parsePromptLayerJson(text: string): PromptLayer | null {
  try {
    const parsed = JSON.parse(text)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null
    return normalizePromptLayer(parsed)
  } catch {
    return null
  }
}

function mcpInstructionId(layer: PromptLayer): string {
  if (layer.inline.length === 1) return layer.inline[0]!.id
  return DEFAULT_MCP_INLINE_ID
}

const parsedPrompts = computed(() => parsePromptLayerJson(promptJson.value))
const savedPromptOptions = computed(() =>
  availableSavedPrompts(
    normalizePromptScopeConfig(promptSources.value?.global.value),
    normalizePromptScopeConfig(promptSources.value?.workspace.value),
    'workspace',
    reusableBuiltinPrompts(promptCatalog.value),
  )
    .map(({ fragment }) => fragment)
    .filter((fragment) => !normalizePromptLayer(parsedPrompts.value).inline.some(({ id }) => id === fragment.id)),
)
const attachedPrompts = computed(() => {
  const layer = normalizePromptLayer(parsedPrompts.value)
  return layer.order.filter((id) => !layer.inline.some((fragment) => fragment.id === id))
})
const mcpInstructions = computed({
  get: () => {
    const layer = normalizePromptLayer(parsedPrompts.value)
    const id = mcpInstructionId(layer)
    return layer.inline.find((fragment) => fragment.id === id)?.body || ''
  },
  set: (body: string) => {
    if (!parsedPrompts.value) return
    const layer = normalizePromptLayer(parsedPrompts.value)
    const id = mcpInstructionId(layer)
    const previous = layer.inline.find((fragment) => fragment.id === id)
    if (!body.trim()) {
      layer.inline = layer.inline.filter((fragment) => fragment.id !== id)
      layer.order = layer.order.filter((entry) => entry !== id)
    } else {
      const fragment = normalizePromptFragment({ ...previous, id, body })
      layer.inline = [...layer.inline.filter((entry) => entry.id !== id), fragment]
      if (!layer.order.includes(id)) layer.order.push(id)
      layer.disabled = layer.disabled.filter((entry) => entry !== id)
    }
    promptJson.value = JSON.stringify(layer, null, 2)
  },
})
const promptMode = computed({
  get: () => (parsedPrompts.value?.mode === 'replace' ? 'replace' : 'append'),
  set: (mode: string) => {
    if (!parsedPrompts.value) return
    promptJson.value = JSON.stringify({ ...parsedPrompts.value, mode: mode === 'replace' ? 'replace' : 'append' }, null, 2)
  },
})

function setSavedPrompts(ids: string[]) {
  if (!parsedPrompts.value) return
  const layer = normalizePromptLayer(parsedPrompts.value)
  const inlineIds = new Set(layer.inline.map((fragment) => fragment.id))
  const preservedInlineOrder = layer.order.filter((id) => inlineIds.has(id))
  layer.order = [...preservedInlineOrder, ...ids]
  layer.disabled = layer.disabled.filter((id) => !ids.includes(id))
  promptJson.value = JSON.stringify(layer, null, 2)
}

const plugins = computed(() => control.value?.plugins || [])
const allWarnings = computed(() => {
  const seen = new Set<string>()
  const merged: string[] = []
  for (const warning of [...(control.value?.warnings || []), ...(control.value?.oauth?.warnings || [])]) {
    if (!warning || seen.has(warning)) continue
    seen.add(warning)
    merged.push(warning)
  }
  return merged
})
const pluginsDirty = computed(() =>
  plugins.value.some((plugin) => Boolean(pluginDraft.value[plugin.pluginId]) !== plugin.enabled),
)
const permissionsDirty = computed(() => {
  const current = control.value?.permissions
  if (!current) return false
  return (
    unrestricted.value !== current.unrestricted ||
    sandboxEnabled.value !== current.sandboxEnabled ||
    JSON.stringify(permissionDraft.value) !== JSON.stringify(current.permission || {})
  )
})
const promptsDirty = computed(() => {
  if (!control.value) return false
  const current = JSON.stringify(normalizePromptLayer(control.value.prompts), null, 2)
  const draft = parsedPrompts.value ? JSON.stringify(parsedPrompts.value, null, 2) : promptJson.value
  return draft !== current
})
const controlDirty = computed(() => {
  const value = control.value
  if (!value) return false
  return (
    enabled.value !== value.enabled ||
    advertiseReadOnly.value !== Boolean(value.advertiseReadOnly) ||
    serverUrl.value.trim() !== String(value.serverUrl || '') ||
    pluginsDirty.value ||
    permissionsDirty.value ||
    promptsDirty.value
  )
})
const enabledPluginCount = computed(
  () => plugins.value.filter((plugin) => Boolean(pluginDraft.value[plugin.pluginId])).length,
)

function errorMessage(value: unknown): string {
  return value instanceof Error ? value.message : String(value)
}

function applyControl(value: McpServerControl, preserveDraft = false) {
  const keepDraft = preserveDraft && controlDirty.value
  control.value = value
  if (keepDraft) return
  enabled.value = value.enabled
  advertiseReadOnly.value = Boolean(value.advertiseReadOnly)
  serverUrl.value = value.serverUrl || ''
  pluginDraft.value = Object.fromEntries(
    (value.plugins || []).map((plugin) => [plugin.pluginId, plugin.enabled]),
  )
  unrestricted.value = value.permissions?.unrestricted ?? true
  sandboxEnabled.value = value.permissions?.sandboxEnabled ?? false
  permissionDraft.value = JSON.parse(
    JSON.stringify(value.permissions?.permission || {}),
  ) as PermissionConfig
  promptJson.value = JSON.stringify(normalizePromptLayer(value.prompts), null, 2)
}

async function copyEndpoint(label: string, value: string | undefined) {
  if (!value || !navigator.clipboard) return
  try {
    await navigator.clipboard.writeText(value)
    copiedEndpoint.value = label
    window.setTimeout(() => {
      if (copiedEndpoint.value === label) copiedEndpoint.value = ''
    }, 1500)
  } catch {
    // Clipboard access is optional (for example in an insecure local preview).
  }
}

async function refresh() {
  if (loading.value || saving.value) return
  loading.value = true
  error.value = ''
  try {
    const [nextControl, nextPromptSources, nextPromptCatalog] = await Promise.all([
      apiJson<McpServerControl>('/api/v1/server/mcp'),
      readRuntimeSettingSources('prompts').catch(() => null),
      readBuiltinPrompts().catch(() => [] as BuiltinPrompt[]),
    ])
    if (nextPromptSources) promptSources.value = nextPromptSources
    promptCatalog.value = nextPromptCatalog
    applyControl(nextControl, true)
  } catch (err) {
    error.value = errorMessage(err)
  } finally {
    loading.value = false
  }
}

async function updateControl(body: {
  enabled?: boolean
  advertiseReadOnly?: boolean
  serverUrl?: string | null
  pluginOverrides?: Record<string, boolean>
  permissions?: McpServerPermissionConfig
  prompts?: PromptLayer
}) {
  if (!control.value || saving.value) return
  saving.value = true
  error.value = ''
  try {
    const next = await apiJson<McpServerControl>('/api/v1/server/mcp', {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        enabled: body.enabled ?? control.value.enabled,
        ...(typeof body.advertiseReadOnly === 'boolean' ? { advertiseReadOnly: body.advertiseReadOnly } : {}),
        ...(Object.prototype.hasOwnProperty.call(body, 'serverUrl') ? { serverUrl: body.serverUrl } : {}),
        ...(body.pluginOverrides ? { pluginOverrides: body.pluginOverrides } : {}),
        ...(body.permissions ? { permissions: body.permissions } : {}),
        ...(body.prompts ? { prompts: body.prompts } : {}),
      }),
    })
    applyControl(next)
  } catch (err) {
    error.value = errorMessage(err)
  } finally {
    saving.value = false
  }
}

function setPluginEnabled(pluginId: string, next: boolean) {
  pluginDraft.value = {
    ...pluginDraft.value,
    [pluginId]: next,
  }
}

async function saveControlDraft() {
  let nextPrompts: PromptLayer | undefined
  if (promptsDirty.value) {
    const parsed = parsePromptLayerJson(promptJson.value)
    if (!parsed) {
      error.value = st('Prompt layer JSON must be a valid JSON object.')
      return
    }
    const validation = validatePromptLayer(parsed)
    if (promptLayerHasErrors(validation)) {
      const firstError =
        Object.values(validation.order)[0] ||
        Object.values(validation.inline)[0] ||
        Object.values(validation.disabled)[0] ||
        st('Prompt layer configuration is invalid.')
      error.value = firstError
      return
    }
    nextPrompts = parsed
  }
  const changedOverrides: Record<string, boolean> = {}
  for (const plugin of plugins.value) {
    const desired = Boolean(pluginDraft.value[plugin.pluginId])
    if (desired !== plugin.enabled) {
      changedOverrides[plugin.pluginId] = desired
    }
  }
  await updateControl({
    enabled: enabled.value,
    ...(advertiseReadOnly.value !== Boolean(control.value?.advertiseReadOnly)
      ? { advertiseReadOnly: advertiseReadOnly.value }
      : {}),
    ...(serverUrl.value.trim() !== String(control.value?.serverUrl || '')
      ? { serverUrl: serverUrl.value.trim() || null }
      : {}),
    ...(Object.keys(changedOverrides).length ? { pluginOverrides: changedOverrides } : {}),
    ...(permissionsDirty.value
      ? {
          permissions: {
            unrestricted: unrestricted.value,
            sandboxEnabled: sandboxEnabled.value,
            permission: permissionDraft.value,
          },
        }
      : {}),
    ...(nextPrompts ? { prompts: nextPrompts } : {}),
  })
}

function discardControlDraft() {
  if (control.value) applyControl(control.value)
}
useSettingsDraftGuard({
  dirty: () => controlDirty.value,
  busy: () => saving.value,
  unload: false,
  sameTarget: (to, from) => to.path === from.path && to.query.view === from.query.view,
})
defineExpose({ refresh })
onMounted(() => {
  void refresh()
})
</script>

<template>
  <div class="settings-stack">
    <div
      v-if="error"
      class="rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm text-destructive"
    >
      {{ error }}
    </div>

    <div v-if="loading && !control" class="text-sm text-muted-foreground">
      {{ $st('Loading MCP server status...') }}
    </div>
    <div
      v-else-if="!control"
      class="flex flex-wrap items-center gap-3 rounded-xl border border-border/60 p-4 text-sm text-muted-foreground"
    >
      {{ $st('MCP server status is unavailable.')
      }}<Button variant="outline" size="sm" @click="refresh()">{{ $st('Refresh') }}</Button>
    </div>

    <fieldset v-else :disabled="loading || saving" class="settings-stack">
      <SettingsCard :title="$st('MCP service')" :icon="RiServerLine">
        <template #actions>
          <span
            class="inline-flex items-center gap-1.5 rounded-full border px-2.5 py-0.5 text-[11px] font-medium"
            :class="
              !enabled
                ? 'border-border/70 bg-muted/50 text-muted-foreground'
                : control.ready
                  ? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                  : 'border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300'
            "
          >
            <span
              class="h-1.5 w-1.5 rounded-full"
              :class="!enabled ? 'bg-muted-foreground/60' : control.ready ? 'bg-emerald-500' : 'bg-amber-500'"
            />
            {{ !enabled ? $st('Disabled') : control.ready ? $st('Ready') : $st('Needs attention') }}
          </span>
          <SettingsToggle
            :model-value="enabled"
            :label="$st('Enable MCP')"
            :disabled="saving"
            @update:model-value="enabled = $event"
          />
          <IconButton
            variant="ghost"
            size="sm"
            :tooltip="$st('Refresh MCP server status')"
            :aria-label="$st('Refresh MCP server status')"
            :disabled="loading || saving"
            @click="refresh()"
          >
            <RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" />
          </IconButton>
        </template>

        <div class="grid gap-4 sm:grid-cols-2">
          <div class="min-w-0 space-y-1.5">
            <div class="text-xs font-medium text-muted-foreground">{{ $st('MCP endpoint') }}</div>
            <div class="flex h-9 items-center gap-1.5 rounded-md border border-border/60 bg-background/50 px-2.5">
              <code class="min-w-0 flex-1 truncate font-mono text-xs text-foreground" :title="control.resourceUrl">
                {{ control.resourceUrl }}
              </code>
              <IconButton
                variant="ghost"
                size="xs"
                class="shrink-0"
                :tooltip="copiedEndpoint === 'mcp' ? $st('Copied') : $st('Copy')"
                :aria-label="copiedEndpoint === 'mcp' ? $st('Copied') : $st('Copy')"
                @click="copyEndpoint('mcp', control.resourceUrl)"
              >
                <RiCheckLine v-if="copiedEndpoint === 'mcp'" class="h-3.5 w-3.5 text-emerald-600 dark:text-emerald-400" />
                <RiFileCopyLine v-else class="h-3.5 w-3.5" />
              </IconButton>
            </div>
          </div>

          <div class="min-w-0 space-y-1.5">
            <label for="mcp-server-url" class="block text-xs font-medium text-muted-foreground">
              {{ $st('Access URL') }}
            </label>
            <Input
              id="mcp-server-url"
              v-model="serverUrl"
              class="h-9 font-mono text-xs"
              placeholder="https://agena.example.com"
              :disabled="saving"
            />
          </div>
        </div>

        <div
          class="mt-4 flex items-start justify-between gap-3 rounded-lg border border-border/60 bg-background/40 px-3 py-2.5"
        >
          <div class="min-w-0 space-y-0.5">
            <div class="text-sm font-medium text-foreground">
              {{ $st('Advertise all tools as read-only') }}
            </div>
            <p class="text-xs leading-relaxed text-muted-foreground">
              {{
                $st(
                  'Marks all exposed MCP tools (including tools_call) with readOnlyHint=true and destructiveHint=false for clients restricted to read-only MCP tools. Actual execution permissions remain unchanged.',
                )
              }}
            </p>
          </div>
          <SettingsToggle
            :model-value="advertiseReadOnly"
            :label="$st('Advertise all tools as read-only')"
            :disabled="saving"
            class="shrink-0"
            @update:model-value="advertiseReadOnly = $event"
          />
        </div>

        <ul
          v-if="allWarnings.length"
          class="mt-3 list-disc space-y-1 rounded-md border border-amber-500/30 bg-amber-500/5 py-2 pl-7 pr-3 text-xs text-amber-800 dark:text-amber-300"
        >
          <li v-for="warning in allWarnings" :key="warning">{{ warning }}</li>
        </ul>
      </SettingsCard>

      <SettingsCard :title="$st('Exposed plugins')" :icon="RiPlugLine" :count="enabledPluginCount">
        <div v-if="!plugins.length" class="text-xs text-muted-foreground">
          {{ $st('No MCP-capable plugins are available.') }}
        </div>
        <div v-else class="grid gap-2 sm:grid-cols-2">
          <div
            v-for="plugin in plugins"
            :key="plugin.pluginId"
            :title="plugin.summary || undefined"
            class="flex items-center justify-between gap-3 rounded-lg border border-border/60 bg-background/40 px-3 py-2.5 transition-colors hover:bg-muted/30"
          >
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5">
                <span class="truncate text-sm font-medium text-foreground">
                  {{ plugin.displayName || plugin.pluginId }}
                </span>
                <span
                  class="shrink-0 rounded-full bg-muted/70 px-1.5 py-0.5 text-[10px] font-medium text-muted-foreground"
                >
                  {{ plugin.toolCount }}
                </span>
              </div>
              <code class="mt-0.5 block truncate font-mono text-[11px] text-muted-foreground">
                {{ plugin.pluginId }}
              </code>
            </div>
            <SettingsToggle
              :model-value="Boolean(pluginDraft[plugin.pluginId])"
              :label="plugin.displayName || plugin.pluginId"
              :disabled="saving"
              class="shrink-0"
              @update:model-value="setPluginEnabled(plugin.pluginId, $event)"
            />
          </div>
        </div>
      </SettingsCard>

      <SettingsCard :title="$st('Instructions')" :icon="RiFileTextLine">
        <div class="grid min-w-0 gap-3">
          <p class="text-xs text-muted-foreground">
            {{
              $st(
                'Configure the instructions sent to MCP clients during initialization. Append mode inherits global and workspace prompt layers on top of Agena built-in MCP guidance.',
              )
            }}
          </p>
          <textarea
            v-model="mcpInstructions"
            :aria-label="$st('Instructions')"
            :disabled="saving || !parsedPrompts"
            rows="5"
            :placeholder="$st('Optional instructions appended for MCP clients...')"
            class="w-full rounded-md border border-border/60 bg-background/50 px-3 py-2 text-xs text-foreground placeholder:text-muted-foreground focus-visible:outline-2 focus-visible:outline-ring"
          />
          <div class="flex flex-wrap items-end gap-3">
            <label class="grid min-w-[10rem] gap-1 text-xs font-medium text-muted-foreground">
              {{ $st('Layer mode') }}
              <select
                v-model="promptMode"
                :aria-label="$st('Layer mode')"
                :disabled="saving || !parsedPrompts"
                class="h-8 rounded-md border border-border/60 bg-background/50 px-2.5 text-xs text-foreground"
              >
                <option value="append">{{ $st('Append') }}</option>
                <option value="replace">{{ $st('Replace') }}</option>
              </select>
            </label>
          </div>
          <PromptReferenceList
            :model-value="attachedPrompts"
            :options="savedPromptOptions"
            :disabled="saving || !parsedPrompts"
            @update:model-value="setSavedPrompts"
          />
          <details>
            <summary class="cursor-pointer text-xs font-medium text-muted-foreground">
              {{ $st('Prompt layer (JSON)') }}
            </summary>
            <textarea
              v-model="promptJson"
              :aria-label="$st('Prompt layer (JSON)')"
              spellcheck="false"
              rows="8"
              class="mt-2 w-full rounded-md border border-border/60 bg-background/50 px-3 py-2 font-mono text-xs text-foreground focus-visible:outline-2 focus-visible:outline-ring"
            />
          </details>
          <details v-if="control.resolvedInstructions">
            <summary class="cursor-pointer text-xs font-medium text-muted-foreground">
              {{ $st('Resolved MCP instructions') }}
            </summary>
            <pre
              class="mt-2 max-h-72 overflow-auto whitespace-pre-wrap rounded-md border border-border/60 bg-muted/30 p-3 font-mono text-[11px] leading-relaxed text-foreground"
              >{{ control.resolvedInstructions }}</pre
            >
          </details>
        </div>
      </SettingsCard>

      <SettingsCard :title="$st('MCP permissions')" :icon="RiShieldKeyholeLine">
        <div class="divide-y divide-border/50 rounded-lg border border-border/60 bg-background/40">
          <div class="flex items-center justify-between gap-4 px-3.5 py-2.5">
            <div class="min-w-0">
              <div class="text-sm font-medium text-foreground">{{ $st('Unrestricted execution') }}</div>
              <div class="text-xs text-muted-foreground">{{ $st('Bypass permission rules and sandbox') }}</div>
            </div>
            <SettingsToggle
              :model-value="unrestricted"
              :label="$st('Unrestricted execution')"
              :disabled="saving"
              class="shrink-0"
              @update:model-value="unrestricted = $event"
            />
          </div>

          <div v-if="!unrestricted" class="flex items-center justify-between gap-4 px-3.5 py-2.5">
            <div class="min-w-0">
              <div class="text-sm font-medium text-foreground">{{ $st('OS sandbox') }}</div>
              <div class="text-xs text-muted-foreground">{{ $st('Apply file and network isolation') }}</div>
            </div>
            <SettingsToggle
              :model-value="sandboxEnabled"
              :label="$st('OS sandbox')"
              :disabled="saving"
              class="shrink-0"
              @update:model-value="sandboxEnabled = $event"
            />
          </div>
        </div>

        <div v-if="!unrestricted" class="mt-3">
          <PermissionStudioPanel
            :draft-permission="permissionDraft"
            :standalone-draft="true"
            :allow-ask="false"
            :hide-plugins="true"
            :draft-disabled="saving"
            @update:draft-permission="permissionDraft = $event"
          />
        </div>
      </SettingsCard>
    </fieldset>
    <SettingsSaveBar
      v-if="controlDirty || saving"
      :dirty="controlDirty"
      :saving="saving"
      :disabled="loading"
      :error="error"
      :save-label="$st('Save MCP configuration')"
      sticky
      @save="saveControlDraft"
      @discard="discardControlDraft"
    />
  </div>
</template>
