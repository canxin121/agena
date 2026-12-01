<script setup lang="ts">
import { useSettingsDraftGuard } from './useSettingsDraftGuard'
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRoute } from 'vue-router'
import { RiCpuLine, RiStackLine } from '@remixicon/vue'

import SettingsCard from './SettingsCard.vue'
import AcpAgentsPanel from './AcpAgentsPanel.vue'
import AgentProfilesPanel from './AgentProfilesPanel.vue'
import AgentProfileDefaultsPanel from './AgentProfileDefaultsPanel.vue'
import PromptLibraryPanel from './PromptLibraryPanel.vue'
import SystemPromptPanel from './SystemPromptPanel.vue'
import { resolveSettingsSessionId } from './settingsSessionScope'
import ServerSettingField from '@/components/settings/ServerSettingField.vue'
import SettingsSectionWorkbench from '@/components/settings/workbench/SettingsSectionWorkbench.vue'
import { SETTINGS_DEFAULT_SUBPAGE, buildSettingsSubpages } from '@/components/settings/settingsNavigationCatalog'
import { lastSessionId } from '@/lib/lastSession'
import { useChatStoreUnscoped } from '@/stores/chat'
import { settingsText as st } from '@/i18n/settingsText'

const { t } = useI18n()
const props = defineProps<{ activePage: string; scope: string; sessionId?: string }>()
const route = useRoute()
const chat = useChatStoreUnscoped()
const configLayer = computed(() => (props.scope === 'workspace' ? 'workspace' : 'global'))
const defaultsScope = computed(() =>
  props.scope === 'global' || props.scope === 'workspace' ? props.scope : undefined,
)
const workspaceConfigPath = ref('')
const autoCompactionField = ref<InstanceType<typeof ServerSettingField> | null>(null)
const thresholdPercentField = ref<InstanceType<typeof ServerSettingField> | null>(null)
const tokensField = ref<InstanceType<typeof ServerSettingField> | null>(null)
const maxTurnsField = ref<InstanceType<typeof ServerSettingField> | null>(null)
const titleFields = ref<InstanceType<typeof ServerSettingField>[]>([])
const acpAgentsPanel = ref<InstanceType<typeof AcpAgentsPanel> | null>(null)
const agentProfilesPanel = ref<InstanceType<typeof AgentProfilesPanel> | null>(null)
const promptLibraryPanel = ref<InstanceType<typeof PromptLibraryPanel> | null>(null)
const systemPromptPanel = ref<InstanceType<typeof SystemPromptPanel> | null>(null)
const profileDefaultsPanel = ref<InstanceType<typeof AgentProfileDefaultsPanel> | null>(null)
const saving = computed(() => profileDefaultsPanel.value?.saving || systemPromptPanel.value?.saving)
const dirty = computed(() => profileDefaultsPanel.value?.dirty || systemPromptPanel.value?.dirty)

useSettingsDraftGuard({
  dirty: () => Boolean(dirty.value),
  busy: () => Boolean(saving.value),
  dialog: () => ({
    title: st('Discard unsaved changes?'),
  }),
  sameTarget: (to) =>
    to.path === route.path &&
    to.query.scope === route.query.scope &&
    to.query.view === route.query.view &&
    (props.scope !== 'session' ||
      resolveSettingsSessionId(to.query.targetSessionId, lastSessionId.value || chat.selectedSessionId) ===
        props.sessionId),
})

const titleOptions = computed(() => [
  {
    path: 'session.auto_title.enabled',
    label: st('Automatically name sessions'),
    description: st(
      'Name new sessions in the background and update misleading titles. Manually assigned names are preserved.',
    ),
    kind: 'boolean' as const,
    defaultValue: true,
  },
  {
    path: 'session.auto_title.message_interval',
    label: st('User messages between title checks'),
    description: st(
      'After initial naming and third-message calibration, wait this many new user messages before another check.',
    ),
    kind: 'number' as const,
    defaultValue: 5,
  },
  {
    path: 'session.auto_title.cooldown_seconds',
    label: st('Title check cooldown (seconds)'),
    description: st('Minimum time between later title checks. Set to 0 to use only the message interval.'),
    kind: 'number' as const,
    defaultValue: 300,
  },
])

async function refresh() {
  await Promise.all(
    [
      ...titleFields.value,
      autoCompactionField.value,
      thresholdPercentField.value,
      tokensField.value,
      maxTurnsField.value,
      acpAgentsPanel.value,
      agentProfilesPanel.value,
      promptLibraryPanel.value,
      systemPromptPanel.value,
      profileDefaultsPanel.value,
    ].map((field) => field?.refresh()),
  )
}
defineExpose({ refresh })

const pages = computed(() => buildSettingsSubpages('runtime-session'))
</script>

<template>
  <SettingsSectionWorkbench
    section="runtime-session"
    :pages="pages"
    :active-page="activePage"
    :active-scope="scope"
    :workspace-config-path="scope === 'workspace' ? workspaceConfigPath : undefined"
    :default-page="SETTINGS_DEFAULT_SUBPAGE['runtime-session']"
    v-slot="{ activePage }"
  >
    <AcpAgentsPanel v-if="activePage === 'acp-agents'" ref="acpAgentsPanel" />
    <div v-else-if="activePage === 'agent-profiles'" class="settings-stack">
      <AgentProfileDefaultsPanel v-if="defaultsScope" ref="profileDefaultsPanel" :scope="defaultsScope" />
      <AgentProfilesPanel
        ref="agentProfilesPanel"
        :scope="scope"
        :session-id="sessionId"
        @workspace-config-path="workspaceConfigPath = $event"
      />
    </div>
    <PromptLibraryPanel
      v-else-if="activePage === 'prompt-library'"
      ref="promptLibraryPanel"
      :scope="scope === 'workspace' ? 'workspace' : 'global'"
      @workspace-config-path="workspaceConfigPath = $event"
    />
    <SystemPromptPanel
      v-else-if="activePage === 'system-prompt'"
      ref="systemPromptPanel"
      :scope="scope === 'session' ? 'session' : configLayer"
      :session-id="sessionId"
      @workspace-config-path="workspaceConfigPath = $event"
    />
    <div v-else id="settings-session-behavior" class="settings-columns">
      <SettingsCard :title="$st('Automatic session titles')" :icon="RiCpuLine">
        <ServerSettingField
          v-for="field in titleOptions"
          :key="field.path"
          ref="titleFields"
          v-bind="field"
          :target-layer="configLayer"
          compact
        />
      </SettingsCard>
      <SettingsCard id="settings-context-management" :title="$st('Context management')" :icon="RiStackLine">
        <ServerSettingField
          ref="autoCompactionField"
          path="session.compaction.auto"
          :label="t('settings.tui.fields.autoCompaction')"
          :description="t('settings.tui.fields.autoCompactionDescription')"
          kind="boolean"
          :default-value="true"
          :target-layer="configLayer"
          @loaded="workspaceConfigPath = $event.workspace.config_path || ''"
          compact
        />
        <ServerSettingField
          ref="thresholdPercentField"
          path="session.compaction.threshold_percent"
          :label="st('Auto-compaction trigger (%)')"
          :description="
            st(
              'Optional percentage (1–100) of the model’s usable input budget that triggers automatic compaction. Individual models can override compaction rules in Models & providers.',
            )
          "
          kind="number"
          include-empty
          :placeholder="st('Automatic')"
          :target-layer="configLayer"
          compact
        />
        <ServerSettingField
          ref="tokensField"
          path="session.compaction.reserved_tokens"
          :label="t('settings.tui.fields.reservedTokens')"
          :description="
            st(
              'Leave empty to derive headroom from the model’s usable input budget. A value of 0 uses the entire input budget before compaction.',
            )
          "
          kind="number"
          include-empty
          :placeholder="st('Automatic')"
          :target-layer="configLayer"
          compact
        />
        <ServerSettingField
          ref="maxTurnsField"
          path="session.max_turns"
          :label="st('Maximum model turns per run')"
          :description="
            st(
              'Limit how many model turns a single run may take. Leave empty for the default of 500, or enter 0 for unlimited.',
            )
          "
          kind="number"
          include-empty
          placeholder="500"
          :target-layer="configLayer"
          compact
        />
      </SettingsCard>
    </div>
  </SettingsSectionWorkbench>
</template>
