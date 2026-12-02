<script setup lang="ts">
import { computed, ref } from 'vue'
import { RiPlugLine, RiResetLeftLine } from '@remixicon/vue'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import SearchInput from '@/components/ui/SearchInput.vue'
import type { PluginRuntimeStatus } from '@/features/pluginWeb/hub'
import { settingsText as st } from '@/i18n/settingsText'
import SettingsToggle from '../SettingsToggle.vue'
import { pluginStateLabel } from '../pluginLabels'

const props = defineProps<{
  plugins: PluginRuntimeStatus[]
  local?: Record<string, boolean>
  inherited?: Record<string, boolean>
  scope?: string
  inheritedSource?: string
  expanded?: boolean
  editable: boolean
  disabled: boolean
  loadFailed: boolean
}>()
const emit = defineEmits<{ change: [id: string, enabled: boolean | undefined]; retry: [] }>()
const search = ref('')
const onlyDisabled = ref(false)
const showSources = computed(() => props.scope !== 'global')
const localSourceLabel = computed(() => (props.scope === 'profile' ? st('This profile') : st('This scope')))
const resetLabel = computed(() => (props.scope === 'global' ? st('Reset to defaults') : st('Use inherited value')))
const rows = computed(() => {
  const installed = new Map(props.plugins.map((plugin) => [plugin.plugin_id, plugin]))
  const local = props.local ?? {}
  const inherited = props.inherited ?? {}
  const ids = new Set([...installed.keys(), ...Object.keys(inherited), ...Object.keys(local)])
  return [...ids]
    .map((id) => {
      const status = installed.get(id)
      const overridden = Object.hasOwn(local, id)
      return {
        id,
        title: status?.display_name || id,
        runtimeState: status?.state === 'running' ? '' : status?.state,
        enabled: overridden ? local[id] : (inherited[id] ?? true),
        overridden,
      }
    })
    .sort((left, right) => left.title.localeCompare(right.title) || left.id.localeCompare(right.id))
})
const disabledCount = computed(() => rows.value.filter((row) => !row.enabled).length)
const visibleRows = computed(() => {
  const query = search.value.trim().toLocaleLowerCase()
  return rows.value.filter(
    (row) =>
      (!onlyDisabled.value || !row.enabled) &&
      (!query || [row.title, row.id].some((value) => value.toLocaleLowerCase().includes(query))),
  )
})
function clearFilters() {
  search.value = ''
  onlyDisabled.value = false
}
</script>

<template>
  <section
    class="permission-plugin-table"
    :class="{ 'without-source': !showSources }"
    :aria-label="$st('Plugins')"
    data-permission-plugin-access
  >
    <header class="rule-table-toolbar">
      <h3 class="rule-table-title">
        <RiPlugLine class="h-4 w-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        {{ $st('Plugins') }}<span class="rule-table-count">{{ rows.length }}</span>
      </h3>
      <SearchInput
        v-model="search"
        class="rule-table-search"
        input-class="h-8 text-[13px] shadow-none"
        :placeholder="$st('Search plugins')"
        :input-aria-label="$st('Search plugins')"
        :input-title="$st('Search plugins')"
        :show-search-button="false"
        :clear-aria-label="$st('Clear search')"
        :clear-title="$st('Clear search')"
      />
      <div class="rule-table-actions">
        <Button
          type="button"
          size="sm"
          class="h-8 gap-1 px-2 text-[13px] shadow-none"
          :variant="onlyDisabled ? 'secondary' : 'outline'"
          :aria-pressed="onlyDisabled"
          @click="onlyDisabled = !onlyDisabled"
        >
          {{ $st('Disabled only') }}
          <span v-if="disabledCount" class="rule-table-count">{{ disabledCount }}</span>
        </Button>
      </div>
    </header>
    <div v-if="loadFailed" class="rule-table-empty mb-2 justify-between text-xs" role="status">
      {{ $st('The installed plugin list is unavailable.') }}
      <Button type="button" size="sm" variant="ghost" @click="emit('retry')">{{ $st('Retry') }}</Button>
    </div>
    <div v-if="visibleRows.length" :class="{ 'max-h-[22rem] overflow-y-auto': !expanded }">
      <table class="rule-table" role="table" :aria-label="$st('Plugins')">
        <colgroup>
          <col />
          <col class="rule-table-mode-column" />
          <col v-if="showSources" class="rule-table-source-column" />
          <col v-if="editable" class="rule-table-action-column" />
        </colgroup>
        <thead role="rowgroup" :class="{ 'sticky top-0 z-10': !expanded }">
          <tr role="row">
            <th scope="col">{{ $st('Plugin') }}</th>
            <th scope="col">{{ $st('Status') }}</th>
            <th v-if="showSources" scope="col">{{ $st('Source') }}</th>
            <th v-if="editable" scope="col" class="rule-table-action-heading">{{ $st('Actions') }}</th>
          </tr>
        </thead>
        <tbody role="rowgroup">
          <tr
            v-for="row in visibleRows"
            :key="row.id"
            role="row"
            class="rule-table-row"
            :class="{ 'is-inherited': showSources && scope !== 'effective' && !row.overridden }"
            :data-permission-plugin="row.id"
          >
            <td class="rule-table-target">
              <div class="rule-table-target-content" :title="row.id">
                <div v-if="row.title !== row.id" class="font-medium">{{ row.title }}</div>
                <div :class="{ 'text-xs text-muted-foreground': row.title !== row.id }">
                  <code class="font-mono">{{ row.id }}</code>
                  <span v-if="row.runtimeState" class="text-xs text-muted-foreground">
                    · {{ pluginStateLabel(row.runtimeState) }}
                  </span>
                </div>
              </div>
            </td>
            <td class="rule-table-mode">
              <div class="flex min-w-0 flex-wrap items-center gap-1.5">
                <SettingsToggle
                  v-if="editable"
                  :model-value="row.enabled"
                  :label="row.title"
                  :disabled="disabled"
                  @update:model-value="emit('change', row.id, $event)"
                />
                <span class="permission-rule-mode" :data-mode="row.enabled ? 'allow' : 'deny'">
                  {{ row.enabled ? $st('Enabled') : $st('Disabled') }}
                </span>
              </div>
            </td>
            <td v-if="showSources" class="rule-table-source">
              <span class="permission-rule-source">
                {{
                  scope === 'effective'
                    ? $st('Effective')
                    : row.overridden
                      ? localSourceLabel
                      : inheritedSource || $st('Parent configuration')
                }}
              </span>
            </td>
            <td v-if="editable" class="rule-table-row-actions">
              <IconButton
                v-if="row.overridden"
                type="button"
                variant="ghost"
                size="sm"
                class="h-8 w-8"
                :tooltip="resetLabel"
                :aria-label="`${resetLabel} · ${row.title}`"
                :disabled="disabled"
                @click="emit('change', row.id, undefined)"
                ><RiResetLeftLine class="h-4 w-4"
              /></IconButton>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="!loadFailed || search || onlyDisabled" class="rule-table-empty">
      <span>{{ $st('No matching plugins.') }}</span>
      <Button v-if="search || onlyDisabled" type="button" variant="ghost" size="sm" @click="clearFilters">
        {{ onlyDisabled ? $st('Clear filters') : $st('Clear search') }}
      </Button>
    </div>
  </section>
</template>

<style scoped>
@reference '../../../style.css';

.permission-plugin-table {
  container: permission-rules / inline-size;
  min-width: 0;
  padding: 0.5625rem 0.75rem 0.625rem;
}
.rule-table-toolbar {
  display: grid;
  grid-template-columns: minmax(0, max-content) minmax(5rem, 1fr) minmax(0, max-content);
  grid-template-areas: 'heading search actions';
  align-items: center;
  gap: 0.375rem 0.5625rem;
  min-width: 0;
  padding-bottom: 0.5rem;
}
.rule-table-title {
  grid-area: heading;
  display: inline-flex;
  align-items: center;
  gap: 0.375rem;
  min-width: 0;
  font-size: 0.8125rem;
  font-weight: 650;
  line-height: 1.3;
  overflow-wrap: anywhere;
}
.rule-table-count {
  @apply rounded-md bg-muted/45 px-1.5 text-xs font-medium tabular-nums text-muted-foreground;
}
.rule-table-search {
  grid-area: search;
  min-width: 0;
  width: min(100%, 13rem);
  justify-self: end;
}
.rule-table-actions {
  grid-area: actions;
  min-width: 0;
}
.rule-table-actions :deep(button) {
  max-width: 100%;
  height: auto;
  min-height: 2rem;
  white-space: normal;
  line-height: 1.25;
}
.rule-table {
  width: 100%;
  table-layout: fixed;
  border-collapse: collapse;
  font-size: 0.8125rem;
}
.rule-table-mode-column {
  width: 9rem;
}
.rule-table-source-column {
  width: 6.25rem;
}
.rule-table-action-column {
  width: 5rem;
}
.rule-table thead {
  @apply text-muted-foreground;
  background-color: color-mix(in oklab, var(--color-muted) 30%, var(--color-card));
}
.rule-table th {
  height: 1.875rem;
  text-align: start;
  font-size: 0.75rem;
  font-weight: 550;
  line-height: 1.2;
  overflow-wrap: anywhere;
}
.rule-table th:first-child {
  border-start-start-radius: 0.25rem;
}
.rule-table th:last-child {
  border-start-end-radius: 0.25rem;
}
.rule-table th.rule-table-action-heading,
.rule-table-row-actions {
  text-align: end;
}
.rule-table :is(th, td) {
  padding: 0.1875rem 0.375rem;
  vertical-align: middle;
}
.rule-table-row {
  @apply border-b border-border/45 hover:bg-muted/20;
  height: 2.375rem;
}
.rule-table-row:last-child {
  border-bottom: 0;
}
.rule-table-target-content {
  line-height: 1.4;
  overflow-wrap: anywhere;
}
.rule-table-row.is-inherited .rule-table-target-content {
  @apply text-muted-foreground;
}
.permission-rule-mode {
  @apply inline-block rounded-md px-1.5 py-0.5;
  max-width: 100%;
  font-size: 0.75rem;
  font-weight: 550;
  line-height: 1.3;
  overflow-wrap: anywhere;
}
.permission-rule-mode[data-mode='allow'] {
  @apply bg-primary/10;
}
.permission-rule-mode[data-mode='deny'] {
  @apply bg-destructive/10 text-destructive;
}
.permission-rule-source {
  @apply text-xs text-muted-foreground;
  line-height: 1.3;
  overflow-wrap: anywhere;
}
.rule-table-empty {
  @apply flex flex-wrap items-center gap-2 rounded-md bg-muted/20 px-2.5 py-2 text-muted-foreground;
}
@container permission-rules (max-width: 32rem) {
  .rule-table-toolbar {
    grid-template-columns: minmax(0, 1fr) minmax(0, max-content);
    grid-template-areas: 'heading actions' 'search search';
  }
  .rule-table-search {
    width: 100%;
  }
  .rule-table-actions :deep(button) {
    max-width: 9rem;
  }
}
@container permission-rules (max-width: 33rem) {
  .rule-table,
  .rule-table tbody {
    display: block;
    width: 100%;
  }
  .rule-table colgroup {
    display: none;
  }
  .rule-table thead {
    @apply sr-only;
  }
  .rule-table-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, max-content) auto;
    grid-template-areas:
      'target mode actions'
      'source mode actions';
    align-items: center;
    gap: 0 0.5rem;
    width: 100%;
    min-height: 2.375rem;
    height: auto;
    padding: 0.25rem 0;
  }
  .without-source .rule-table-row {
    grid-template-areas: 'target mode actions';
  }
  .rule-table td {
    display: block;
    min-width: 0;
    padding: 0;
  }
  .rule-table-target {
    grid-area: target;
  }
  .rule-table-mode {
    grid-area: mode;
    max-width: min(9rem, 42cqi);
  }
  .rule-table-source {
    grid-area: source;
  }
  .rule-table-row-actions {
    grid-area: actions;
  }
}
@media (pointer: coarse) {
  .rule-table-row-actions :deep(button) {
    min-height: 2.375rem;
  }
}
</style>
