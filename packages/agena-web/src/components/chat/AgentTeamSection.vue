<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  RiArrowLeftLine,
  RiCheckLine,
  RiCheckboxCircleLine,
  RiCloseCircleLine,
  RiDeleteBin6Line,
  RiExternalLinkLine,
  RiGitBranchLine,
  RiLoader4Line,
  RiLockLine,
  RiRefreshLine,
  RiStopCircleLine,
  RiTeamLine,
  RiTimeLine,
} from '@remixicon/vue'
import Button from '@/components/ui/Button.vue'
import IconButton from '@/components/ui/IconButton.vue'
import {
  discardTeamMemberWorktree,
  fetchSessionTeam,
  fetchTeamMemberWorktreeDiff,
  integrateTeamMemberWorktree,
  shutdownSessionTeam,
  type AgentTeamMemberSnapshot,
  type AgentTeamSnapshot,
  type AgentTeamTaskView,
  type AgentTeamWorktreeDiff,
} from '@/lib/teamApi'
import { useVisibleResource } from '@/pages/chat/useVisibleResource'
import { useChatStore } from '@/stores/chat'
import SessionChip from './SessionChip.vue'

const props = defineProps<{ sessionId: string; busy: boolean }>()
const { t } = useI18n()
const chat = useChatStore()
const open = defineModel<boolean>('open', { default: false })
const actionBusy = ref(false)
const actionError = ref('')
const reviewTarget = ref<string | null>(null)
const worktreeDiff = ref<AgentTeamWorktreeDiff | null>(null)
const worktreeLoading = ref(false)
const worktreeActionBusy = ref(false)
const worktreeFeedback = ref('')
const worktreeError = ref('')
let worktreeDiffRequestSeq = 0

const team = useVisibleResource<AgentTeamSnapshot | null>({
  key: computed(() => props.sessionId),
  minInterval: 1000,
  interval: (): number => {
    const snap = team.data.value
    const hasRunning = snap?.members.some((member) => member.status === 'running') ?? false
    return props.busy || hasRunning ? 4000 : 30000
  },
  load: (sessionId, signal) => fetchSessionTeam(sessionId, signal),
})

const snapshot = computed(() => team.data.value)
const isLeadSession = computed(() => {
  const snap = snapshot.value
  return Boolean(snap && String(snap.lead_session_id) === String(props.sessionId))
})
const hasRunningTeammate = computed(() =>
  Boolean(snapshot.value?.members.some((member) => !member.is_lead && member.status === 'running')),
)

const chipLabel = computed(() => {
  const snap = snapshot.value
  if (!snap) return t('chat.team.title')
  const total = snap.task_counts.total
  if (total > 0) {
    return `${snap.name} · ${snap.task_counts.completed}/${total}`
  }
  return `${snap.name} · ${snap.members.length}`
})

const memberStatusKeys: Record<string, string> = {
  created: 'chat.partStatus.pending',
  idle: 'chat.team.memberIdle',
  running: 'chat.partStatus.running',
  completed: 'chat.partStatus.completed',
  failed: 'chat.partStatus.failed',
  cancelled: 'chat.partStatus.cancelled',
  timed_out: 'chat.operations.status.timed_out',
  interrupted: 'chat.messageItem.interrupted',
  offline: 'chat.team.memberOffline',
}

function memberStatusLabel(member: AgentTeamMemberSnapshot): string {
  const key = memberStatusKeys[member.status]
  return key ? t(key) : member.status
}

function taskStatusLabel(task: AgentTeamTaskView): string {
  if (task.status === 'pending') {
    return task.is_ready ? t('chat.team.taskReady') : t('chat.team.taskWaiting')
  }
  const map: Record<string, string> = {
    in_progress: 'chat.team.taskInProgress',
    completed: 'chat.partStatus.completed',
    blocked: 'chat.team.taskBlocked',
    cancelled: 'chat.partStatus.cancelled',
  }
  const key = map[task.status]
  return key ? t(key) : task.status
}

function formatMicroUsd(microUsd: number): string {
  return (microUsd / 1_000_000).toFixed(4)
}

function formatUnits(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(2)
}

function openMemberSession(member: AgentTeamMemberSnapshot) {
  const targetId = String(member.agent_id)
  if (targetId === String(props.sessionId)) return
  open.value = false
  void chat.selectSession(targetId)
}

async function stopTeammate(target?: string, disband = false) {
  if (actionBusy.value) return
  actionBusy.value = true
  actionError.value = ''
  try {
    await shutdownSessionTeam(props.sessionId, {
      ...(target ? { target } : {}),
      disband,
    })
    await team.refresh()
  } catch (error) {
    actionError.value = error instanceof Error ? error.message : t('chat.team.actionFailed')
  } finally {
    actionBusy.value = false
  }
}

async function openWorktreeReview(memberName: string) {
  reviewTarget.value = memberName
  worktreeFeedback.value = ''
  worktreeError.value = ''
  await loadWorktreeDiff(memberName)
}

function closeWorktreeReview() {
  worktreeDiffRequestSeq += 1
  reviewTarget.value = null
  worktreeDiff.value = null
  worktreeLoading.value = false
  worktreeFeedback.value = ''
  worktreeError.value = ''
}

async function loadWorktreeDiff(memberName: string) {
  const seq = ++worktreeDiffRequestSeq
  worktreeLoading.value = true
  worktreeError.value = ''
  try {
    const result = await fetchTeamMemberWorktreeDiff(props.sessionId, memberName)
    if (seq !== worktreeDiffRequestSeq) return
    worktreeDiff.value = result
  } catch (error) {
    if (seq !== worktreeDiffRequestSeq) return
    worktreeDiff.value = null
    worktreeError.value = error instanceof Error ? error.message : t('chat.team.actionFailed')
  } finally {
    if (seq === worktreeDiffRequestSeq) worktreeLoading.value = false
  }
}

async function runWorktreeIntegrate(checkOnly: boolean) {
  const target = reviewTarget.value
  if (!target || worktreeActionBusy.value) return
  worktreeActionBusy.value = true
  worktreeError.value = ''
  worktreeFeedback.value = ''
  try {
    const result = await integrateTeamMemberWorktree(props.sessionId, target, {
      check_only: checkOnly,
      cleanup_after: !checkOnly,
    })
    if (result) {
      worktreeFeedback.value = result.message
      if (result.cleaned_up) {
        await team.refresh()
        worktreeDiff.value = null
      } else if (!checkOnly) {
        await Promise.all([team.refresh(), loadWorktreeDiff(target)])
      }
    }
  } catch (error) {
    worktreeError.value = error instanceof Error ? error.message : t('chat.team.actionFailed')
  } finally {
    worktreeActionBusy.value = false
  }
}

async function runWorktreeDiscard() {
  const target = reviewTarget.value
  if (!target || worktreeActionBusy.value) return
  worktreeActionBusy.value = true
  worktreeError.value = ''
  worktreeFeedback.value = ''
  try {
    await discardTeamMemberWorktree(props.sessionId, target, { force: true })
    await team.refresh()
    worktreeFeedback.value = t('chat.team.worktreeDiscarded', { member: target })
    worktreeDiff.value = null
  } catch (error) {
    worktreeError.value = error instanceof Error ? error.message : t('chat.team.actionFailed')
  } finally {
    worktreeActionBusy.value = false
  }
}

watch(
  () => props.sessionId,
  () => {
    closeWorktreeReview()
  },
)
watch(
  () => props.busy,
  () => {
    void team.refresh()
  },
)
watch(open, (value) => {
  if (value) {
    actionError.value = ''
    void team.refresh()
  } else {
    closeWorktreeReview()
  }
})
</script>

<template>
  <SessionChip
    v-if="open || snapshot || team.error.value"
    data-team-chip
    :title="snapshot ? `${t('chat.team.title')} · ${snapshot.name}` : t('chat.team.title')"
    :label="chipLabel"
    :hint="chipLabel"
    :open="open"
    :busy="team.loading.value && !snapshot"
    @update:open="open = $event"
  >
    <template #icon>
      <RiTeamLine class="h-3 w-3 shrink-0 text-sky-500" aria-hidden="true" />
    </template>
    <template #actions>
      <Button
        v-if="snapshot?.active && isLeadSession && hasRunningTeammate"
        size="sm"
        variant="ghost"
        :disabled="actionBusy"
        @click="stopTeammate(undefined, false)"
      >
        <RiStopCircleLine aria-hidden="true" />{{ t('chat.team.stopAll') }}
      </Button>
      <Button
        v-if="snapshot?.active && isLeadSession"
        size="sm"
        variant="ghost"
        class="text-destructive hover:text-destructive"
        :disabled="actionBusy"
        @click="stopTeammate(undefined, true)"
      >
        <RiCloseCircleLine aria-hidden="true" />{{ t('chat.team.disband') }}
      </Button>
      <IconButton
        class="h-7 w-7"
        :tooltip="t('common.refresh')"
        :aria-label="t('common.refresh')"
        :disabled="team.loading.value"
        @click="team.refresh()"
      >
        <RiRefreshLine class="h-3.5 w-3.5" />
      </IconButton>
    </template>

    <p v-if="team.error.value || actionError" role="alert" class="mb-2 break-words text-xs text-destructive">
      {{ actionError || team.error.value }}
    </p>

    <p v-else-if="!snapshot" class="text-xs text-muted-foreground">
      {{ t(team.loading.value ? 'common.loading' : 'chat.team.empty') }}
    </p>

    <div v-else-if="reviewTarget" class="space-y-2.5 text-xs">
      <div class="flex items-center justify-between gap-2">
        <Button size="sm" variant="ghost" class="h-7 px-1.5" @click="closeWorktreeReview">
          <RiArrowLeftLine class="h-3.5 w-3.5" aria-hidden="true" />
          {{ t('chat.team.backToTeam') }}
        </Button>
        <span class="truncate font-mono text-[11px] font-medium">{{ reviewTarget }}</span>
        <IconButton
          class="h-6 w-6 shrink-0"
          :tooltip="t('common.refresh')"
          :aria-label="t('common.refresh')"
          :disabled="worktreeLoading"
          @click="loadWorktreeDiff(reviewTarget)"
        >
          <RiRefreshLine class="h-3.5 w-3.5" />
        </IconButton>
      </div>

      <p
        v-if="worktreeError"
        role="alert"
        class="break-words rounded-md bg-destructive/10 px-2 py-1.5 text-destructive"
      >
        {{ worktreeError }}
      </p>
      <p
        v-if="worktreeFeedback"
        class="break-words rounded-md bg-emerald-500/10 px-2 py-1.5 text-emerald-700 dark:text-emerald-400"
      >
        {{ worktreeFeedback }}
      </p>

      <p v-if="worktreeLoading && !worktreeDiff" class="text-muted-foreground">
        {{ t('common.loading') }}
      </p>

      <template v-else-if="worktreeDiff">
        <div class="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground">
          <span class="truncate font-mono" :title="worktreeDiff.worktree_path">{{ worktreeDiff.worktree_path }}</span>
          <span v-if="worktreeDiff.files_changed > 0" class="shrink-0 font-mono">
            {{
              t('chat.team.worktreeStats', {
                files: worktreeDiff.files_changed,
                insertions: worktreeDiff.insertions,
                deletions: worktreeDiff.deletions,
              })
            }}
          </span>
          <span v-else class="shrink-0">{{ t('chat.team.worktreeClean') }}</span>
        </div>

        <ul
          v-if="worktreeDiff.entries.length"
          class="max-h-28 space-y-1 overflow-auto rounded-md border border-border/60 p-1.5"
        >
          <li
            v-for="entry in worktreeDiff.entries"
            :key="`${entry.status}:${entry.path}`"
            class="flex items-center gap-1.5 font-mono text-[11px]"
          >
            <span class="shrink-0 rounded bg-secondary px-1 py-0.5 text-[10px] text-muted-foreground">
              {{ entry.status }}
            </span>
            <span class="min-w-0 truncate" :title="entry.path">{{ entry.path }}</span>
          </li>
        </ul>

        <pre
          v-if="worktreeDiff.diff"
          class="max-h-56 overflow-auto rounded-md border border-border/60 bg-background/90 p-2 font-mono text-[11px] leading-snug"
          >{{ worktreeDiff.diff }}</pre
        >
        <p v-if="worktreeDiff.truncated" class="text-[11px] text-muted-foreground">
          {{ t('chat.team.worktreeDiffTruncated') }}
        </p>

        <div v-if="isLeadSession" class="flex flex-wrap items-center gap-1.5 pt-1">
          <Button
            v-if="worktreeDiff.files_changed > 0"
            size="sm"
            variant="outline"
            :disabled="worktreeActionBusy"
            @click="runWorktreeIntegrate(true)"
          >
            <RiCheckLine class="h-3.5 w-3.5" aria-hidden="true" />
            {{ t('chat.team.worktreeCheck') }}
          </Button>
          <Button
            v-if="worktreeDiff.files_changed > 0"
            size="sm"
            variant="default"
            :disabled="worktreeActionBusy"
            @click="runWorktreeIntegrate(false)"
          >
            <RiGitBranchLine class="h-3.5 w-3.5" aria-hidden="true" />
            {{ t('chat.team.worktreeApply') }}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            class="text-destructive hover:text-destructive"
            :disabled="worktreeActionBusy"
            @click="runWorktreeDiscard"
          >
            <RiDeleteBin6Line class="h-3.5 w-3.5" aria-hidden="true" />
            {{ t('chat.team.worktreeDiscard') }}
          </Button>
        </div>
      </template>
    </div>

    <div v-else class="space-y-3 text-xs">
      <div class="space-y-1.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <span
            class="inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-medium"
            :class="
              snapshot.active ? 'bg-sky-500/15 text-sky-600 dark:text-sky-400' : 'bg-secondary text-muted-foreground'
            "
          >
            {{ t(snapshot.active ? 'chat.team.active' : 'chat.team.disbanded') }}
          </span>
          <span class="text-muted-foreground">
            {{
              t('chat.team.progressSummary', {
                completed: snapshot.task_counts.completed,
                total: snapshot.task_counts.total,
                members: snapshot.members.length,
              })
            }}
          </span>
        </div>
        <p v-if="snapshot.goal" class="whitespace-pre-wrap break-words text-muted-foreground" dir="auto">
          {{ snapshot.goal }}
        </p>
        <div
          v-if="snapshot.budget"
          class="flex flex-wrap items-center gap-1.5 rounded-md border px-2 py-1 text-[11px]"
          :class="
            snapshot.budget.exceeded
              ? 'border-destructive/40 bg-destructive/10 text-destructive'
              : 'border-border/60 bg-secondary/30 text-muted-foreground'
          "
        >
          <span class="font-medium">{{ t('chat.team.budgetLabel') }}</span>
          <span
            v-if="snapshot.budget.max_active_subagents"
            class="rounded bg-background/80 px-1 py-0.5 font-mono text-[10px]"
          >
            {{
              t('chat.team.budgetActive', {
                active: snapshot.budget.active_subagents,
                max: snapshot.budget.max_active_subagents,
              })
            }}
          </span>
          <span
            v-if="snapshot.budget.max_tree_tokens"
            class="rounded bg-background/80 px-1 py-0.5 font-mono text-[10px]"
          >
            {{
              t('chat.team.budgetTokens', {
                used: snapshot.budget.used_tokens,
                max: snapshot.budget.max_tree_tokens,
              })
            }}
          </span>
          <span
            v-if="snapshot.budget.max_tree_cost_microusd"
            class="rounded bg-background/80 px-1 py-0.5 font-mono text-[10px]"
          >
            {{
              t('chat.team.budgetCost', {
                used: formatMicroUsd(snapshot.budget.used_cost_microusd),
                max: formatMicroUsd(snapshot.budget.max_tree_cost_microusd),
              })
            }}
          </span>
          <span
            v-if="snapshot.budget.max_rollout_units"
            class="rounded bg-background/80 px-1 py-0.5 font-mono text-[10px]"
          >
            {{
              t('chat.team.budgetUnits', {
                used: formatUnits(snapshot.budget.used_rollout_units),
                max: formatUnits(snapshot.budget.max_rollout_units),
              })
            }}
          </span>
          <span v-if="snapshot.budget.exceeded" class="font-medium">
            {{ t('chat.team.budgetExceeded') }}
          </span>
        </div>
      </div>

      <section class="space-y-1">
        <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('chat.team.members') }}</h4>
        <ul class="space-y-1">
          <li
            v-for="member in snapshot.members"
            :key="`${member.name}-${member.agent_id}`"
            class="flex items-center gap-2 rounded-md border border-border/60 bg-secondary/20 px-2 py-1.5"
          >
            <div class="min-w-0 flex-1">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="truncate font-medium" dir="auto">{{ member.name }}</span>
                <span
                  v-if="member.is_lead"
                  class="rounded bg-primary/15 px-1 py-0.5 text-[10px] font-medium text-primary"
                >
                  {{ t('chat.team.lead') }}
                </span>
                <span
                  v-else-if="member.profile"
                  class="rounded bg-secondary px-1 py-0.5 font-mono text-[10px] text-muted-foreground"
                >
                  {{ member.profile }}
                </span>
                <span v-if="member.specialty && !member.is_lead" class="truncate text-[11px] text-muted-foreground">
                  {{ member.specialty }}
                </span>
                <button
                  v-if="member.worktree_path && isLeadSession && !member.is_lead"
                  type="button"
                  class="inline-flex items-center gap-0.5 rounded bg-emerald-500/15 px-1.5 py-0.5 font-mono text-[10px] text-emerald-700 transition-colors hover:bg-emerald-500/25 dark:text-emerald-400"
                  :title="`${t('chat.team.reviewWorktree')} · ${member.worktree_path}`"
                  @click="openWorktreeReview(member.name)"
                >
                  <RiGitBranchLine class="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
                  {{ t('chat.team.worktree') }}
                </button>
                <span
                  v-else-if="member.worktree_path"
                  class="inline-flex items-center gap-0.5 rounded bg-emerald-500/15 px-1 py-0.5 font-mono text-[10px] text-emerald-700 dark:text-emerald-400"
                  :title="member.worktree_path"
                >
                  <RiGitBranchLine class="h-2.5 w-2.5 shrink-0" aria-hidden="true" />
                  {{ t('chat.team.worktree') }}
                </span>
              </div>
              <div class="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
                <span>{{ memberStatusLabel(member) }}</span>
                <span v-if="member.active_tasks || member.completed_tasks">
                  {{
                    t('chat.team.memberTaskStats', {
                      active: member.active_tasks,
                      completed: member.completed_tasks,
                    })
                  }}
                </span>
              </div>
            </div>
            <IconButton
              v-if="snapshot.active && isLeadSession && !member.is_lead && member.status === 'running'"
              class="h-6 w-6 shrink-0"
              :tooltip="t('chat.team.stopMember')"
              :aria-label="t('chat.team.stopMember')"
              :disabled="actionBusy"
              @click="stopTeammate(member.name, false)"
            >
              <RiStopCircleLine class="h-3.5 w-3.5 text-destructive" />
            </IconButton>
            <IconButton
              v-if="String(member.agent_id) !== String(sessionId)"
              class="h-6 w-6 shrink-0"
              :tooltip="t('common.open')"
              :aria-label="t('common.open')"
              @click="openMemberSession(member)"
            >
              <RiExternalLinkLine class="h-3.5 w-3.5" />
            </IconButton>
          </li>
        </ul>
      </section>

      <section class="space-y-1">
        <h4 class="text-[11px] font-medium text-muted-foreground">{{ t('chat.team.tasks') }}</h4>
        <p v-if="!snapshot.tasks.length" class="text-muted-foreground">
          {{ t('chat.team.noTasks') }}
        </p>
        <ul v-else class="space-y-1">
          <li
            v-for="task in snapshot.tasks"
            :key="task.id"
            class="rounded-md border border-border/60 bg-background px-2 py-1.5"
          >
            <div class="flex items-start gap-1.5">
              <RiCheckboxCircleLine
                v-if="task.status === 'completed'"
                class="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-500"
                aria-hidden="true"
              />
              <RiLoader4Line
                v-else-if="task.status === 'in_progress'"
                class="mt-0.5 h-3.5 w-3.5 shrink-0 animate-spin text-sky-500"
                aria-hidden="true"
              />
              <RiLockLine
                v-else-if="task.status === 'blocked' || task.open_blockers.length > 0"
                class="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-500"
                aria-hidden="true"
              />
              <RiCloseCircleLine
                v-else-if="task.status === 'cancelled'"
                class="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground"
                aria-hidden="true"
              />
              <RiTimeLine v-else class="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
              <div class="min-w-0 flex-1 space-y-0.5">
                <div class="flex flex-wrap items-center gap-1.5">
                  <span class="font-mono text-[10px] text-muted-foreground">{{ task.id }}</span>
                  <span class="min-w-0 flex-1 break-words font-medium" dir="auto">{{ task.title }}</span>
                  <span class="shrink-0 rounded bg-secondary px-1 py-0.5 text-[10px] text-muted-foreground">
                    {{ taskStatusLabel(task) }}
                  </span>
                </div>
                <div class="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
                  <span v-if="task.owner">{{ t('chat.team.taskOwner', { owner: task.owner }) }}</span>
                  <span v-if="task.open_blockers.length">
                    {{ t('chat.team.blockedBy', { ids: task.open_blockers.join(', ') }) }}
                  </span>
                </div>
                <p
                  v-if="task.result_summary"
                  class="whitespace-pre-wrap break-words text-[11px] text-muted-foreground"
                  dir="auto"
                >
                  {{ task.result_summary }}
                </p>
              </div>
            </div>
          </li>
        </ul>
      </section>
    </div>
  </SessionChip>
</template>
