import { describe, expect, test } from 'bun:test'
import { normalizeAgentTeamResponse } from '../src/lib/teamApi'

describe('teamApi', () => {
  test('returns null when session has no team', () => {
    expect(normalizeAgentTeamResponse({ team: null })).toBeNull()
    expect(normalizeAgentTeamResponse(null)).toBeNull()
  })

  test('normalizes a full session team response with members and task dependencies', () => {
    const team = normalizeAgentTeamResponse({
      team: {
        name: 'release-squad',
        goal: 'Ship v2 cleanly',
        lead_session_id: 42,
        active: true,
        revision: 3,
        created_at_ms: 1000,
        updated_at_ms: 2000,
        members: [
          {
            name: 'lead',
            agent_id: 42,
            is_lead: true,
            profile: 'main',
            specialty: 'Team lead',
            status: 'running',
            active_tasks: 0,
            completed_tasks: 0,
            joined_at_ms: 1000,
          },
          {
            name: 'researcher',
            agent_id: 43,
            is_lead: false,
            profile: 'explore',
            specialty: 'codebase',
            worktree_path: '/tmp/worktrees/researcher',
            status: 'completed',
            active_tasks: 0,
            completed_tasks: 1,
            joined_at_ms: 1200,
          },
        ],
        budget: {
          active_subagents: 1,
          max_active_subagents: 2,
          used_tokens: 1500,
          max_tree_tokens: 10000,
          used_cost_microusd: 4200,
          max_tree_cost_microusd: 50000,
          used_rollout_units: 2,
          max_rollout_units: 10,
          exceeded: false,
        },
        task_counts: {
          total: 2,
          pending: 1,
          ready: 0,
          in_progress: 0,
          completed: 1,
          blocked: 0,
          cancelled: 0,
        },
        tasks: [
          {
            id: 't1',
            title: 'Audit API',
            status: 'completed',
            owner: 'researcher',
            blocked_by: [],
            result_summary: 'Found 2 issues',
            created_by: 'lead',
            created_at_ms: 1000,
            updated_at_ms: 1800,
            is_ready: false,
            open_blockers: [],
          },
          {
            id: 't2',
            title: 'Fix issues',
            status: 'pending',
            owner: null,
            blocked_by: ['t1'],
            created_by: 'lead',
            created_at_ms: 1000,
            updated_at_ms: 1000,
            is_ready: true,
            open_blockers: [],
          },
        ],
      },
    })

    expect(team).not.toBeNull()
    expect(team?.name).toBe('release-squad')
    expect(team?.members).toHaveLength(2)
    expect(team?.tasks).toHaveLength(2)
    expect(team?.tasks[0]?.result_summary).toBe('Found 2 issues')
    expect(team?.tasks[1]?.is_ready).toBe(true)
    expect(team?.task_counts.completed).toBe(1)
    expect(team?.members[1]?.worktree_path).toBe('/tmp/worktrees/researcher')
    expect(team?.budget?.max_active_subagents).toBe(2)
    expect(team?.budget?.max_tree_tokens).toBe(10000)
    expect(team?.budget?.exceeded).toBe(false)
  })
})
