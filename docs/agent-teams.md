# Agent Teams (`agena.team`)

Agena includes a built-in, durable multi-agent **Agent Teams** system (`agena.team`) alongside single-shot subagent delegation (`agena.agent`).

Use `agena.agent.spawn` for bounded single-shot delegations. Use `agena.team.*` when multiple named teammates need to collaborate concurrently over a shared task board with dependencies, atomic task claiming, peer messaging, and controlled shutdown.

## Architecture

- **Durable runtime state**: Team metadata, teammate roster entries, and the shared task board persist in SQLite (`agena_server_state` under `agent-team/{lead_session_id}`) with per-lead async serialization, surviving server restarts without an external coordinator process.
- **Native security boundaries**:
  - Every teammate launches through `SessionManager::spawn_agent`, inheriting Agena's role profiles (`explore`, `worker`, `reviewer`, or custom), permission ceilings, filesystem/network sandbox, worktree isolation, rollout budget caps, and concurrency limits.
  - Lead-only management tools (`agena.team.create`, `agena.team.spawn`, `agena.team.assign`, `agena.team.shutdown`) are blocked for subagents at both the tool-executor capability layer and inside `SessionManager::team_operation`.
  - The host callback `HostClient::team_operation` is scoped exclusively to the bundled `agena.team` plugin.
- **Prompt-cache stability**: The session roster header injected into prompts includes only the static team name, goal, and role hint (`lead` or `teammate`); live execution states and task counts are queried on demand via `agena.team.status` so prompt prefix caching stays intact across turns.

## Built-in Tools (`agena.team`)

| Tool | Who can call | Purpose |
| --- | --- | --- |
| `agena.team.create` | Lead only | Create or reconfigure a team with a shared `goal` and optional initial `tasks`. |
| `agena.team.spawn` | Lead only | Spawn a named teammate with a role `profile`, optional `specialty`, optional ready `task_id` to auto-claim on launch, and optional `isolation: "worktree"` for an isolated Git worktree. |
| `agena.team.assign` | Lead only | Assign or reassign a shared task to a teammate (or `lead`) and optionally wake an idle teammate via followup. |
| `agena.team.shutdown` | Lead only | Stop one `--target` teammate or all active teammates, and optionally `disband: true` while preserving completed task history. |
| `agena.team.status` | Lead & teammates | Inspect live member states, task counts, and the shared task board (`is_ready`, `open_blockers`, `result_summary`). |
| `agena.team.task_create` | Lead & teammates | Add one task or a batch of tasks with `blocked_by` dependencies (cycle-checked). |
| `agena.team.task_claim` | Lead & teammates | Atomically claim a specific ready task or omit `task_id` to claim the next ready unassigned task. |
| `agena.team.task_update` | Lead & teammates | Update task status (`pending`, `in_progress`, `completed`, `blocked`, `cancelled`), owner, blockers, or `result_summary`. Automatically reports `unblocked_task_ids` and notifies the lead mailbox on completion or block. |
| `agena.team.message` | Lead & teammates | Send a direct mailbox message to a peer or `lead` (lead may set `wake: true` to wake an idle teammate). |
| `agena.team.broadcast` | Lead & teammates | Broadcast a message to all other teammates (and optionally `lead`). |
| `agena.team.wait` | Lead & teammates | Wait on the session mailbox for messages, task notices, user input, or timeout without polling. |

## REST API, CLI, and Web UI

- **REST API**:
  - `GET /api/v1/sessions/{session_id}/team` — Returns `{ "team": AgentTeamSnapshot | null }` for either the lead session or any teammate session in that team.
  - `POST /api/v1/sessions/{session_id}/team/shutdown` — Operator endpoint to stop one teammate or all teammates and optionally disband the team (`{ "target"?, "disband"?, "summary"? }`).
- **CLI**:
  ```bash
  agena sessions team 42
  agena sessions team 42 --shutdown --target researcher
  agena sessions team 42 --shutdown --disband --summary "Release verified"
  ```
- **Web Chat**: Sessions belonging to an Agent Team automatically surface an **Agent Team** chip in the session footer showing live member status, Git worktree isolation badges, tree budget usage, click-to-open teammate sessions, shared task board progress/dependencies, and lead controls to stop teammates or disband the team.

## Worktree Isolation & Session-Tree Budget Guardrails

- **Isolated Git worktrees (`isolation: "worktree"`)**: Pass `"isolation": "worktree"` on `agena.team.spawn` (or `agena.agent.spawn`) in any Git project session to give each parallel code-editing teammate its own Git worktree checked out from the repository, honoring `.worktreeinclude` and retaining modified checkouts on settlement (`worktree_path` is reported on the handle and team member snapshot).
- **Native session-tree budget (`session.subagent_budget`)**: Configure guardrails in global or workspace `agena.json` to bound concurrent teammates and cumulative tree usage across the lead and all subagents:

```json
{
  "session": {
    "subagent_budget": {
      "max_active_subagents": 3,
      "max_tree_tokens": 250000,
      "max_tree_cost_microusd": 2000000,
      "on_exceed": "throttle_subagents",
      "throttled_concurrency_cap": 1
    }
  }
}
```

Supported `on_exceed` actions are `block` (fail further model rounds and new spawns), `pause` (settle cleanly and emit a pause notice), and `throttle_subagents` (keep the lead running while capping concurrent active subagents to `throttled_concurrency_cap`). Legacy `session.codex_rollout_budget` remains supported alongside `session.subagent_budget`.
