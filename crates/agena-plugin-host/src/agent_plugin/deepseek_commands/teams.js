((manager, subagents, uuid) => {
    const teams = new Map();
    let currentScope;

    function clone(value) {
        return value === undefined ? undefined : JSON.parse(JSON.stringify(value));
    }

    function normalizeTeamName(name) {
        const raw = typeof name === 'string' && name.trim() ? name.trim() : 'default';
        if (raw.length > 64 || !/^[A-Za-z0-9._-]+$/.test(raw)) {
            throw new TypeError(`Invalid Cordis team name: ${String(name)}`);
        }
        return raw;
    }

    function ensureTeam(name, description) {
        const key = normalizeTeamName(name);
        let team = teams.get(key);
        if (!team) {
            team = {
                id: key,
                name: key,
                description: typeof description === 'string' ? description : '',
                createdAt: Date.now(),
                members: new Map(),
            };
            teams.set(key, team);
        } else if (typeof description === 'string' && description) {
            team.description = description;
        }
        return team;
    }

    function snapshotTeam(team) {
        return Object.freeze({
            id: team.id,
            name: team.name,
            description: team.description,
            createdAt: team.createdAt,
            members: Object.freeze(Array.from(team.members.values(), m => Object.freeze({ ...m }))),
        });
    }

    function control(request, signal) {
        const effective = signal === undefined ? manager.signal : AbortSignal.any([manager.signal, signal]);
        return manager.host('subagent_control', request, effective);
    }

    async function resolveTarget(target, signal) {
        if (typeof target !== 'string' || !target.trim()) {
            throw new TypeError('agentTeams target must be a non-empty teammate name or id');
        }
        const raw = target.trim();
        for (const team of teams.values()) {
            const member = team.members.get(raw);
            if (member?.agentId) return member.agentId;
        }
        try {
            const resolved = await control({ operation: 'resolve', name: raw }, signal);
            if (resolved?.agentId) return resolved.agentId;
        } catch {}
        return raw;
    }

    async function taskOp(payload, signal) {
        const effective = signal === undefined ? manager.signal : AbortSignal.any([manager.signal, signal]);
        const result = await manager.host('team_task', payload, effective);
        if (payload.op === 'create' || payload.op === 'update') {
            manager.emit('team/task-updated', Object.freeze({ op: payload.op, team: payload.team ?? 'default', result: clone(result) }));
        }
        return result;
    }

    const tasks = Object.freeze({
        async create(input) {
            if (!input || typeof input !== 'object' || typeof input.subject !== 'string' || !input.subject.trim()) {
                throw new TypeError('agentTeams.tasks.create requires a non-empty subject');
            }
            const team = input.team !== undefined ? normalizeTeamName(input.team) : undefined;
            const res = await taskOp({
                op: 'create',
                ...(team ? { team } : {}),
                subject: input.subject.trim(),
                description: typeof input.description === 'string' ? input.description : '',
                ...(typeof input.activeForm === 'string' ? { activeForm: input.activeForm } : {}),
                ...(typeof input.owner === 'string' ? { owner: input.owner } : {}),
                ...(Array.isArray(input.blockedBy) ? { blockedBy: input.blockedBy.map(String) } : {}),
                ...(input.metadata && typeof input.metadata === 'object' ? { metadata: input.metadata } : {}),
            }, input.signal);
            return res?.task ?? res;
        },
        async get(taskId, options = {}) {
            if (typeof taskId !== 'string' || !taskId.trim()) {
                throw new TypeError('agentTeams.tasks.get requires a taskId');
            }
            const team = options?.team !== undefined ? normalizeTeamName(options.team) : undefined;
            const res = await taskOp({
                op: 'get',
                ...(team ? { team } : {}),
                taskId: taskId.trim(),
            }, options?.signal);
            return res?.task ?? null;
        },
        async list(options = {}) {
            const team = options?.team !== undefined ? normalizeTeamName(options.team) : undefined;
            const res = await taskOp({
                op: 'list',
                ...(team ? { team } : {}),
                ...(typeof options?.status === 'string' ? { status: options.status } : {}),
                ...(typeof options?.owner === 'string' ? { owner: options.owner } : {}),
            }, options?.signal);
            return Array.isArray(res?.tasks) ? res.tasks : [];
        },
        async update(taskId, patch = {}) {
            if (typeof taskId !== 'string' || !taskId.trim()) {
                throw new TypeError('agentTeams.tasks.update requires a taskId');
            }
            const team = patch?.team !== undefined ? normalizeTeamName(patch.team) : undefined;
            const res = await taskOp({
                op: 'update',
                ...(team ? { team } : {}),
                taskId: taskId.trim(),
                ...(typeof patch.subject === 'string' ? { subject: patch.subject } : {}),
                ...(typeof patch.description === 'string' ? { description: patch.description } : {}),
                ...(typeof patch.activeForm === 'string' ? { activeForm: patch.activeForm } : {}),
                ...(typeof patch.owner === 'string' ? { owner: patch.owner } : {}),
                ...(typeof patch.status === 'string' ? { status: patch.status } : {}),
                ...(Array.isArray(patch.addBlocks) ? { addBlocks: patch.addBlocks.map(String) } : {}),
                ...(Array.isArray(patch.addBlockedBy) ? { addBlockedBy: patch.addBlockedBy.map(String) } : {}),
                ...(patch.metadata && typeof patch.metadata === 'object' ? { metadata: patch.metadata } : {}),
            }, patch?.signal);
            return res?.task ?? res;
        },
        claim(taskId, owner, options = {}) {
            return tasks.update(taskId, { ...options, owner: String(owner ?? ''), status: 'in_progress' });
        },
        complete(taskId, summary, options = {}) {
            const metadata = summary ? { ...(options?.metadata ?? {}), summary: String(summary) } : options?.metadata;
            return tasks.update(taskId, { ...options, status: 'completed', ...(metadata ? { metadata } : {}) });
        },
        delete(taskId, options = {}) {
            return tasks.update(taskId, { ...options, status: 'deleted' });
        },
    });

    const service = Object.freeze({
        createTeam(spec = {}) {
            const team = ensureTeam(spec.name, spec.description);
            if (Array.isArray(spec.members)) {
                for (const member of spec.members) {
                    if (typeof member === 'string' && member.trim()) {
                        team.members.set(member.trim(), { name: member.trim(), status: 'registered' });
                    } else if (member && typeof member === 'object' && typeof member.name === 'string') {
                        team.members.set(member.name.trim(), {
                            name: member.name.trim(),
                            role: typeof member.role === 'string' ? member.role : undefined,
                            status: 'registered',
                        });
                    }
                }
            }
            return snapshotTeam(team);
        },
        getTeam(name) {
            const key = normalizeTeamName(name);
            const team = teams.get(key);
            return team ? snapshotTeam(team) : undefined;
        },
        listTeams() {
            return Array.from(teams.values(), snapshotTeam);
        },
        deleteTeam(name) {
            return teams.delete(normalizeTeamName(name));
        },
        async spawnTeammate(spec) {
            if (!spec || typeof spec !== 'object') {
                throw new TypeError('agentTeams.spawnTeammate requires an options object');
            }
            const team = ensureTeam(spec.team);
            const memberName = typeof spec.name === 'string' && spec.name.trim()
                ? spec.name.trim()
                : `teammate-${uuid().slice(0, 8)}`;
            const promptBlocks = typeof spec.prompt === 'string'
                ? [{ type: 'text', text: spec.prompt }]
                : Array.isArray(spec.prompt)
                    ? spec.prompt
                    : null;
            if (!promptBlocks || !promptBlocks.length) {
                throw new TypeError('agentTeams.spawnTeammate requires a prompt string or content blocks');
            }
            const runId = uuid();
            const provider = typeof spec.provider === 'string' && spec.provider.trim()
                ? spec.provider.trim()
                : 'spawn';
            const request = {
                runId,
                provider,
                name: memberName,
                ...(typeof spec.childId === 'string' ? { childId: spec.childId } : {}),
                ...(currentScope?.selfId ? { parentId: currentScope.selfId } : {}),
                label: typeof spec.label === 'string' && spec.label.trim() ? spec.label.trim() : `${team.name}/${memberName}`,
                prompt: promptBlocks,
                ...(typeof spec.cwd === 'string' ? { cwd: spec.cwd } : {}),
                ...(typeof spec.agentType === 'string' ? { agentPreset: spec.agentType } : {}),
                ...(typeof spec.agentPreset === 'string' ? { agentPreset: spec.agentPreset } : {}),
                ...(spec.model ? { agentOptions: { model: typeof spec.model === 'string' ? { model: spec.model } : spec.model } } : {}),
                ...(spec.maxDepth !== undefined ? { maxDepth: spec.maxDepth } : {}),
                delivery: spec.delivery === 'push' ? 'push' : 'pull',
            };
            const signal = spec.signal === undefined
                ? manager.signal
                : AbortSignal.any([manager.signal, spec.signal]);
            const started = await manager.host('subagent_start', request, signal);
            const entry = {
                team: team.name,
                name: memberName,
                runId,
                agentId: started?.agentId ?? started?.childId ?? runId,
                status: 'running',
            };
            team.members.set(memberName, entry);
            manager.emit('team/member-joined', Object.freeze({ ...entry }));
            return Object.freeze({ ...entry });
        },
        async listMembers(teamName, options = {}) {
            const key = teamName !== undefined ? normalizeTeamName(teamName) : undefined;
            const scope = currentScope?.rootId ? currentScope : await control({ operation: 'scope' }, options?.signal).catch(() => null);
            const live = scope?.rootId
                ? await control({ operation: 'list', parentId: scope.rootId }, options?.signal).catch(() => [])
                : [];
            const liveList = Array.isArray(live) ? live : Array.isArray(live?.members) ? live.members : [];
            const roster = key
                ? Array.from(teams.get(key)?.members.values() ?? [])
                : Array.from(teams.values()).flatMap(t => Array.from(t.members.values()));
            const byId = new Map();
            for (const member of roster) byId.set(member.agentId ?? member.name, { ...member });
            for (const member of liveList) {
                const id = member.agentId ?? member.id ?? member.name;
                byId.set(id, { ...(byId.get(id) ?? {}), ...member });
            }
            return Array.from(byId.values(), item => Object.freeze(item));
        },
        async sendMessage(input) {
            if (!input || typeof input !== 'object') {
                throw new TypeError('agentTeams.sendMessage requires an options object');
            }
            const targetId = await resolveTarget(input.to ?? input.targetId ?? input.recipient, input.signal);
            const payload = {
                operation: 'message',
                targetId,
                ...(typeof input.content === 'string' ? { text: input.content } : {}),
                ...(typeof input.text === 'string' && input.content === undefined ? { text: input.text } : {}),
                ...(Array.isArray(input.blocks) ? { blocks: input.blocks } : {}),
            };
            const result = await control(payload, input.signal);
            manager.emit('team/message', Object.freeze({
                team: input.team ? normalizeTeamName(input.team) : 'default',
                to: targetId,
            }));
            return result;
        },
        async broadcast(input) {
            if (!input || typeof input !== 'object') {
                throw new TypeError('agentTeams.broadcast requires an options object');
            }
            const members = await service.listMembers(input.team, { signal: input.signal });
            const recipients = members.filter(m => {
                const id = m.agentId ?? m.id;
                return id && id !== currentScope?.selfId;
            });
            const deliveries = [];
            for (const member of recipients) {
                const targetId = member.agentId ?? member.id;
                const delivery = await service.sendMessage({
                    to: targetId,
                    content: input.content ?? input.text,
                    blocks: input.blocks,
                    team: input.team,
                    signal: input.signal,
                });
                deliveries.push({ to: targetId, result: delivery });
            }
            return deliveries;
        },
        async interrupt(target, options = {}) {
            const targetId = await resolveTarget(target, options?.signal);
            return control({ operation: 'interrupt', targetId }, options?.signal);
        },
        tasks,
        on: manager.on,
        once: manager.once,
    });

    manager.on('subagent/end', event => {
        for (const team of teams.values()) {
            for (const [name, member] of team.members.entries()) {
                if (member.runId === event?.runId || member.agentId === event?.agentId) {
                    const updated = { ...member, status: event?.stopReason ?? 'ended' };
                    team.members.set(name, updated);
                    manager.emit('team/member-ended', Object.freeze(updated));
                }
            }
        }
    });

    return {
        service,
        enter(scope) { currentScope = scope; },
        leave() { currentScope = undefined; },
    };
})
