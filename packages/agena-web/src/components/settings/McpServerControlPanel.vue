<script setup lang="ts">
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { computed, onMounted, ref } from 'vue'
import { RiRefreshLine } from '@remixicon/vue'

import SettingsSaveBar from '@/components/settings/SettingsSaveBar.vue'
import PermissionStudioPanel from './PermissionStudioPanel.vue'
import SettingsCard from './SettingsCard.vue'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import Input from '@/components/ui/Input.vue'
import { apiJson } from '@/lib/api'
import type { PermissionConfig } from '@/lib/permissionConfig'
import { settingsText as st } from '@/i18n/settingsText'

type McpOAuthStatus = {
  configured: boolean
  passwordConfigured: boolean
  ready: boolean
  authorizationServerKind: string
  registrationMethods: string[]
  tokenEndpointAuthMethods: string[]
  pkceMethods: string[]
  oidcSupported: boolean
  warnings: string[]
  scope: string
  issuer: string
  authorizationEndpoint: string
  tokenEndpoint: string
  revocationEndpoint: string
  protectedResourceMetadata: string
  authorizationServerMetadata: string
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
  serverUrl: string | null
  resourceUrl: string
  ready: boolean
  warnings: string[]
  plugins?: McpServerPluginControl[]
  permissions?: McpServerPermissionConfig
  oauth: McpOAuthStatus
}

const loading = ref(false)
const saving = ref(false)
const error = ref('')
const control = ref<McpServerControl | null>(null)
const enabled = ref(false)
const serverUrl = ref('')
const pluginDraft = ref<Record<string, boolean>>({})
const unrestricted = ref(true)
const sandboxEnabled = ref(false)
const permissionDraft = ref<PermissionConfig>({})
const copiedEndpoint = ref('')

const oauth = computed(() => control.value?.oauth || null)
const plugins = computed(() => control.value?.plugins || [])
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
const controlDirty = computed(() => {
  const value = control.value
  if (!value) return false
  return (
    enabled.value !== value.enabled ||
    serverUrl.value.trim() !== String(value.serverUrl || '') ||
    pluginsDirty.value ||
    permissionsDirty.value
  )
})
const mcpSurfaceSummary = computed(() => {
  const value = control.value
  if (!value) return ''
  if (!value.enabled) {
    return st('The /mcp endpoint is disabled. The management API remains available so it can be enabled again.')
  }
  return st(
    'The /mcp endpoint is available. Discovery is public and every tool call requires an OAuth access token unless the tool itself is marked safe for anonymous use.',
  )
})

function errorMessage(value: unknown): string {
  return value instanceof Error ? value.message : String(value)
}

function applyControl(value: McpServerControl, preserveDraft = false) {
  const keepDraft = preserveDraft && controlDirty.value
  control.value = value
  if (keepDraft) return
  enabled.value = value.enabled
  serverUrl.value = value.serverUrl || ''
  pluginDraft.value = Object.fromEntries(
    (value.plugins || []).map((plugin) => [plugin.pluginId, plugin.enabled]),
  )
  unrestricted.value = value.permissions?.unrestricted ?? true
  sandboxEnabled.value = value.permissions?.sandboxEnabled ?? false
  permissionDraft.value = JSON.parse(
    JSON.stringify(value.permissions?.permission || {}),
  ) as PermissionConfig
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
    applyControl(await apiJson<McpServerControl>('/api/v1/server/mcp'), true)
  } catch (err) {
    error.value = errorMessage(err)
  } finally {
    loading.value = false
  }
}

async function updateControl(body: {
  enabled?: boolean
  serverUrl?: string | null
  pluginOverrides?: Record<string, boolean>
  permissions?: McpServerPermissionConfig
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
        ...(Object.prototype.hasOwnProperty.call(body, 'serverUrl') ? { serverUrl: body.serverUrl } : {}),
        ...(body.pluginOverrides ? { pluginOverrides: body.pluginOverrides } : {}),
        ...(body.permissions ? { permissions: body.permissions } : {}),
      }),
    })
    applyControl(next)
  } catch (err) {
    error.value = errorMessage(err)
  } finally {
    saving.value = false
  }
}

function toggleEnabled() {
  enabled.value = !enabled.value
}

function togglePlugin(pluginId: string) {
  pluginDraft.value = {
    ...pluginDraft.value,
    [pluginId]: !pluginDraft.value[pluginId],
  }
}

function toggleUnrestricted() {
  unrestricted.value = !unrestricted.value
}

function toggleSandbox() {
  sandboxEnabled.value = !sandboxEnabled.value
}

async function saveControlDraft() {
  const changedOverrides: Record<string, boolean> = {}
  for (const plugin of plugins.value) {
    const desired = Boolean(pluginDraft.value[plugin.pluginId])
    if (desired !== plugin.enabled) {
      changedOverrides[plugin.pluginId] = desired
    }
  }
  await updateControl({
    enabled: enabled.value,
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

    <fieldset v-else :disabled="loading || saving" class="settings-columns">
      <SettingsCard
        :title="$st('MCP surface')"
      >
        <template #actions
          ><IconButton
            variant="outline"
            size="sm"
            :tooltip="$st('Refresh MCP server status')"
            :aria-label="$st('Refresh MCP server status')"
            :disabled="loading || saving"
            @click="refresh()"
            ><RiRefreshLine class="h-4 w-4" :class="loading ? 'animate-spin' : ''" /></IconButton
        ></template>
        <div class="settings-toolbar mb-2.5 justify-between">
          <div>
            <div class="mt-1 text-xs text-muted-foreground">
              {{ mcpSurfaceSummary }}
            </div>
          </div>
          <Button :variant="enabled ? 'outline' : 'default'" :disabled="saving" @click="toggleEnabled">
            {{ enabled ? $st('Disable MCP') : $st('Enable MCP') }}
          </Button>
        </div>

        <div
          class="rounded-md border px-3 py-3 text-xs"
          :class="control.ready ? 'border-emerald-500/30 bg-emerald-500/5' : 'border-amber-500/30 bg-amber-500/5'"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="font-medium">
              {{ control.ready ? $st('MCP connection ready') : $st('MCP connection needs attention') }}
            </div>
            <div class="flex min-w-0 items-start gap-2">
              <code class="break-all">{{ control.resourceUrl }}</code>
              <Button size="sm" variant="ghost" @click="copyEndpoint('mcp', control.resourceUrl)">
                {{ copiedEndpoint === 'mcp' ? $st('Copied') : $st('Copy') }}
              </Button>
            </div>
          </div>
          <ul v-if="control.warnings.length" class="mt-2 list-disc space-y-1 pl-4 text-muted-foreground">
            <li v-for="warning in control.warnings" :key="warning">{{ warning }}</li>
          </ul>
        </div>
      </SettingsCard>
      <SettingsCard :title="$st('Connection addresses')">
        <div class="min-w-0 space-y-2">
          <label for="mcp-server-url" class="text-sm font-medium">{{ $st('Agena access URL') }}</label>
          <Input
            id="mcp-server-url"
            v-model="serverUrl"
            class="font-mono text-xs"
            placeholder="https://agena.example.com / 127.0.0.1:3210"
            :disabled="saving"
          />
          <p class="text-xs leading-relaxed text-muted-foreground">
            {{
              $st(
                'Enter the address used to access Agena. MCP and OAuth addresses are configured automatically. Leave empty to use the local listener address.',
              )
            }}
          </p>
          <p class="text-xs leading-relaxed text-muted-foreground">
            {{ $st('Remote connections require HTTPS. Localhost and loopback IP addresses also support HTTP.') }}
          </p>
        </div>
      </SettingsCard>
      <SettingsCard
        class="settings-columns-wide"
        :title="$st('Exposed plugins')"
        :description="
          $st(
            'Choose which MCP-capable plugins are exposed on the MCP surface. Changes apply to both HTTP /mcp and CLI stdio connections.',
          )
        "
      >
        <div v-if="!plugins.length" class="text-xs text-muted-foreground">
          {{ $st('No MCP-capable plugins are available.') }}
        </div>
        <div v-else class="grid gap-2 sm:grid-cols-2">
          <div
            v-for="plugin in plugins"
            :key="plugin.pluginId"
            class="flex items-start justify-between gap-3 rounded-md border border-border/60 bg-card/30 px-3 py-2.5 text-xs"
          >
            <div class="min-w-0 flex-1 space-y-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="font-medium text-foreground">{{ plugin.displayName || plugin.pluginId }}</span>
                <code class="text-[11px] text-muted-foreground">{{ plugin.pluginId }}</code>
                <span
                  class="rounded border border-border/60 px-1.5 py-0.5 text-[10px] text-muted-foreground"
                >
                  {{ plugin.defaultEnabled ? $st('Default') : $st('Opt-in') }}
                </span>
                <span class="text-[11px] text-muted-foreground">
                  {{ plugin.toolCount }}
                </span>
              </div>
              <p v-if="plugin.summary" class="leading-relaxed text-muted-foreground">
                {{ plugin.summary }}
              </p>
            </div>
            <Button
              size="sm"
              :variant="pluginDraft[plugin.pluginId] ? 'default' : 'outline'"
              :aria-pressed="Boolean(pluginDraft[plugin.pluginId])"
              :disabled="saving"
              class="shrink-0"
              @click="togglePlugin(plugin.pluginId)"
            >
              {{ pluginDraft[plugin.pluginId] ? $st('Enabled') : $st('Disabled') }}
            </Button>
          </div>
        </div>
      </SettingsCard>
      <SettingsCard
        class="settings-columns-wide"
        :title="$st('MCP permissions')"
        :description="
          $st(
            'Configure unified permissions and sandbox isolation for all MCP tool calls. MCP has no interactive approval prompt, so ask is unavailable; use allow, auto (AI approval model), or deny.',
          )
        "
      >
        <div class="space-y-3">
          <div
            class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-border/60 bg-card/30 px-3 py-2.5 text-xs"
          >
            <div class="min-w-0 flex-1 space-y-1">
              <div class="font-medium text-foreground">{{ $st('Unrestricted execution') }}</div>
              <p class="leading-relaxed text-muted-foreground">
                {{
                  unrestricted
                    ? $st(
                        'All MCP tool calls bypass permission checks and OS sandbox isolation. Disable this to enforce the MCP permission policy below.',
                      )
                    : $st(
                        'MCP tool calls are evaluated against the MCP permission policy below (allow, auto, or deny).',
                      )
                }}
              </p>
            </div>
            <Button
              size="sm"
              :variant="unrestricted ? 'outline' : 'default'"
              :aria-pressed="unrestricted"
              :disabled="saving"
              class="shrink-0"
              @click="toggleUnrestricted"
            >
              {{ unrestricted ? $st('Unrestricted') : $st('Policy enforced') }}
            </Button>
          </div>

          <div
            v-if="!unrestricted"
            class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-border/60 bg-card/30 px-3 py-2.5 text-xs"
          >
            <div class="min-w-0 flex-1 space-y-1">
              <div class="font-medium text-foreground">{{ $st('OS sandbox isolation') }}</div>
              <p class="leading-relaxed text-muted-foreground">
                {{
                  $st(
                    'Run MCP tool executions inside the OS sandbox according to the file and network rules below.',
                  )
                }}
              </p>
            </div>
            <Button
              size="sm"
              :variant="sandboxEnabled ? 'default' : 'outline'"
              :aria-pressed="sandboxEnabled"
              :disabled="saving"
              class="shrink-0"
              @click="toggleSandbox"
            >
              {{ sandboxEnabled ? $st('Enabled') : $st('Disabled') }}
            </Button>
          </div>

          <div v-if="!unrestricted" class="pt-1">
            <PermissionStudioPanel
              :draft-permission="permissionDraft"
              :standalone-draft="true"
              :allow-ask="false"
              :hide-plugins="true"
              :draft-disabled="saving"
              @update:draft-permission="permissionDraft = $event"
            />
          </div>
        </div>
      </SettingsCard>
      <SettingsCard
        class="settings-columns-wide"
        :title="$st('OAuth authorization')"
        :description="
          $st(
            'ChatGPT discovers these endpoints from the MCP server. Do not paste ChatGPT client secrets here. Client metadata documents (CIMD) and dynamic client registration are both supported.',
          )
        "
      >
        <div class="settings-control-grid">
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">{{ $st('Password status') }}</div>
            <div class="mt-1 font-medium">
              {{ oauth?.passwordConfigured ? $st('Using server password') : $st('Not configured') }}
            </div>
          </div>
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">{{ $st('Scope') }}</div>
            <code class="mt-1 block">{{ oauth?.scope || 'agena:tools' }}</code>
          </div>
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">{{ $st('OAuth readiness') }}</div>
            <div class="mt-1 font-medium">
              {{ oauth?.ready ? $st('ready') : $st('not ready') }} · {{ oauth?.authorizationServerKind || '—' }}
            </div>
          </div>
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">{{ $st('Client registration') }}</div>
            <div class="mt-1 font-medium">{{ oauth?.registrationMethods.join(' / ') || '—' }}</div>
          </div>
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">{{ $st('Token client auth / PKCE') }}</div>
            <div class="mt-1 font-medium">
              {{ oauth?.tokenEndpointAuthMethods.join(' / ') || '—' }} ·
              {{ oauth?.pkceMethods.join(' / ') || '—' }}
            </div>
          </div>
          <div class="rounded-md border border-border/60 p-3 text-xs">
            <div class="text-muted-foreground">OIDC</div>
            <div class="mt-1 font-medium">{{ oauth?.oidcSupported ? $st('supported') : $st('not advertised') }}</div>
          </div>
        </div>
        <ul v-if="oauth?.warnings.length" class="list-disc space-y-1 pl-4 text-xs text-amber-700 dark:text-amber-300">
          <li v-for="warning in oauth.warnings" :key="warning">{{ warning }}</li>
        </ul>
        <p class="mt-4 text-xs leading-relaxed text-muted-foreground">
          {{
            $st(
              'Web, TUI, and MCP OAuth use the same server password, configured with AGENA_SERVER_PASSWORD or --password.',
            )
          }}
        </p>
      </SettingsCard>

      <details v-if="oauth" class="settings-columns-wide min-w-0 rounded-lg border border-border/60 bg-card/30 p-3">
        <summary class="cursor-pointer text-sm font-medium">{{ $st('OAuth discovery endpoints') }}</summary>
        <dl class="mt-3 grid gap-2 text-xs">
          <div
            v-for="entry in [
              ['Protected resource metadata', oauth?.protectedResourceMetadata],
              ['Authorization server metadata', oauth?.authorizationServerMetadata],
              ['Authorization endpoint', oauth?.authorizationEndpoint],
              ['Token endpoint', oauth?.tokenEndpoint],
              ['Revocation endpoint', oauth?.revocationEndpoint],
            ]"
            :key="entry[0]"
            class="settings-toolbar"
          >
            <dt class="flex-[0_1_12rem] text-muted-foreground">{{ entry[0] }}</dt>
            <dd class="flex min-w-0 flex-[1_1_16rem] items-center gap-2">
              <code class="min-w-0 flex-1 break-all">{{ entry[1] || '—' }}</code>
              <Button
                v-if="entry[1]"
                class="shrink-0"
                size="sm"
                variant="ghost"
                @click="copyEndpoint(entry[0], entry[1])"
              >
                {{ copiedEndpoint === entry[0] ? $st('Copied') : $st('Copy') }}
              </Button>
            </dd>
          </div>
        </dl>
      </details>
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
