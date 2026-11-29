import crypto from 'node:crypto';
import * as moduleApi from 'node:module';
import readline from 'node:readline';

const protoWrite = process.stdout.write.bind(process.stdout);
// Keep protocol stdout clean even when user plugin code logs to stdout.
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => console.error(...args);

const send = (payload) => protoWrite(`${JSON.stringify(payload)}\n`);

let manager = null;
let cordisModule = null;
let activeRun = null;

function registerVirtualModules(virtualModules) {
    if (typeof moduleApi.registerHooks === 'function') {
        moduleApi.registerHooks({
            resolve(specifier, context, nextResolve) {
                if (Object.hasOwn(virtualModules, specifier)) {
                    return { shortCircuit: true, url: `agena-virtual:${specifier}` };
                }
                return nextResolve(specifier, context);
            },
            load(url, context, nextLoad) {
                if (url.startsWith('agena-virtual:')) {
                    const key = url.slice('agena-virtual:'.length);
                    if (Object.hasOwn(virtualModules, key)) {
                        return { shortCircuit: true, format: 'module', source: virtualModules[key] };
                    }
                }
                return nextLoad(url, context);
            },
        });
        return;
    }
    if (typeof moduleApi.register === 'function') {
        const hookSource = `
let map = {};
export async function initialize(data) { map = data?.virtualModules ?? {}; }
export async function resolve(specifier, context, nextResolve) {
  if (Object.hasOwn(map, specifier)) return { shortCircuit: true, url: 'agena-virtual:' + specifier };
  return nextResolve(specifier, context);
}
export async function load(url, context, nextLoad) {
  if (url.startsWith('agena-virtual:')) {
    const key = url.slice('agena-virtual:'.length);
    if (Object.hasOwn(map, key)) return { shortCircuit: true, format: 'module', source: map[key] };
  }
  return nextLoad(url, context);
}
`;
        const dataUrl = `data:text/javascript;base64,${Buffer.from(hookSource, 'utf8').toString('base64')}`;
        moduleApi.register(dataUrl, { data: { virtualModules } });
    }
}

async function drainActive(allowWait, deadlineMs) {
    let ticks = 0;
    while (true) {
        await Promise.resolve();
        if (activeRun && activeRun.settled) {
            const finished = activeRun;
            activeRun = null;
            if (finished.rejected) {
                return { ok: true, state: 'rejected', error: finished.error };
            }
            return { ok: true, state: 'done', value: finished.value };
        }
        if (manager && manager.hasPendingRequests()) {
            const requests = manager.requests(Boolean(allowWait));
            if (requests.length > 0) {
                return { ok: true, state: 'host', requests, hostPending: true };
            }
        }
        if (Date.now() >= deadlineMs) {
            activeRun = null;
            return { ok: false, error: 'Cordis JavaScript timed out or was cancelled' };
        }
        ticks += 1;
        if (ticks <= 8) {
            await new Promise((resolve) => setImmediate(resolve));
        } else {
            await new Promise((resolve) => setTimeout(resolve, 4));
        }
    }
}

async function drainBackground(deadlineMs) {
    let ticks = 0;
    while (true) {
        await Promise.resolve();
        if (manager && manager.hasPendingRequests()) {
            const requests = manager.requests(false);
            if (requests.length > 0) {
                return { ok: true, state: 'host', requests, hostPending: true };
            }
        }
        if (ticks >= 4 || !manager || !manager.hasPendingRequests()) {
            return { ok: true, state: 'done' };
        }
        if (Date.now() >= deadlineMs) {
            return { ok: false, error: 'Cordis background callback timed out or was cancelled' };
        }
        ticks += 1;
        await new Promise((resolve) => setImmediate(resolve));
    }
}

async function handle(message) {
    switch (message.op) {
        case 'init': {
            globalThis.agenaCordisRandomUuid = () => crypto.randomUUID();
            const virtualModules = { ...(message.virtualModules ?? {}) };
            if (!message.url.startsWith('file:')) {
                virtualModules[message.url] = message.source;
            }
            registerVirtualModules(virtualModules);

            const create = (0, eval)(message.scripts.moduleServices);
            const newManager = (0, eval)(message.scripts.mcpManager);
            manager = newManager(message.initialMcp ?? null, () => false);

            const createSkills = (0, eval)(message.scripts.skillsService);
            const skills = createSkills(manager);
            const newPrompt = (0, eval)(message.scripts.promptModule);
            const prompt = newPrompt(manager);
            const registries = { prompt, skills, jobs: undefined };

            let subagentsService = undefined;
            if (message.workflowConfig) {
                const createSubagents = (0, eval)(message.scripts.subagentsService);
                subagentsService = createSubagents(
                    manager,
                    () => crypto.randomUUID(),
                    message.workflowConfig.providers,
                    message.workflowConfig.subagentMaxDepth,
                    message.workflowConfig.subagentMaxActive,
                );
                registries.subagents = subagentsService;
            }

            const createTeams = (0, eval)(message.scripts.teamsService);
            registries.teams = createTeams(manager, subagentsService, () => crypto.randomUUID());

            const openStorage = (0, eval)(message.scripts.storageModule);
            const storage = openStorage(
                manager,
                message.initialStorage ?? null,
                message.storageBinding ?? null,
            );

            let workflow = undefined;
            if (message.workflowConfig) {
                const createWorkflow = (0, eval)(message.scripts.workflowEngine);
                workflow = createWorkflow(
                    manager,
                    () => crypto.randomUUID(),
                    message.workflowConfig.maxTotalAgents,
                    message.workflowConfig.jobPolicy ?? null,
                    message.workflowConfig.providerNames ?? [],
                );
            }

            const entryMod = await import(message.url);
            let observedServices = [];
            const report = (wire) => {
                observedServices = JSON.parse(wire);
            };
            cordisModule = await create(
                entryMod,
                message.config ?? {},
                manager,
                registries,
                storage,
                workflow,
                report,
            );
            return { ok: true, services: observedServices };
        }
        case 'catalog': {
            return { ok: true, value: cordisModule.catalog };
        }
        case 'storage_startup': {
            return { ok: true, value: cordisModule.storageStartup() };
        }
        case 'skill_snapshot': {
            if (message.storage !== undefined && message.storage !== null) {
                cordisModule.refreshStorage(message.storage);
            }
            const value = await cordisModule.skillSnapshot({ cwd: message.cwd });
            return { ok: true, value };
        }
        case 'run_begin': {
            manager.update(message.mcp ?? null);
            cordisModule.refreshStorage(message.storage ?? null);
            for (const outcome of message.subagentOutcomes ?? []) {
                cordisModule.subagentSettled(outcome);
            }
            const state = { settled: false, rejected: false, value: undefined, error: undefined };
            activeRun = state;
            Promise.resolve()
                .then(() => cordisModule[message.method](message.input, message.scope))
                .then(
                    (value) => {
                        state.settled = true;
                        state.value = value;
                    },
                    (error) => {
                        state.settled = true;
                        state.rejected = true;
                        state.error = error instanceof Error ? (error.message || String(error)) : String(error);
                    },
                );
            return drainActive(message.allowWait, Number(message.deadline) || Date.now() + 5000);
        }
        case 'run_resume': {
            for (const outcome of message.subagentOutcomes ?? []) {
                cordisModule.subagentSettled(outcome);
            }
            if (message.reply !== undefined) {
                manager.resume(message.reply);
            }
            if (message.event !== undefined) {
                manager.sessionEvent(message.event);
            }
            return drainActive(message.allowWait, Number(message.deadline) || Date.now() + 5000);
        }
        case 'bg_begin': {
            if (message.hasExchange) {
                manager.enterBackground();
            }
            try {
                if (message.kind === 'update_status') {
                    manager.update(message.snapshot ?? null);
                } else if (message.kind === 'session_event') {
                    manager.sessionEvent(message.event);
                } else if (message.kind === 'advance_subagents') {
                    for (const outcome of message.subagentOutcomes ?? []) {
                        cordisModule.subagentSettled(outcome);
                    }
                }
                const drained = await drainBackground(Number(message.deadline) || Date.now() + 5000);
                if (drained.state !== 'host' && message.hasExchange) {
                    manager.leaveBackground();
                }
                return drained;
            } catch (error) {
                if (message.hasExchange) {
                    try { manager.leaveBackground(); } catch {}
                }
                throw error;
            }
        }
        case 'bg_resume': {
            try {
                if (message.reply !== undefined) {
                    manager.resume(message.reply);
                }
                const drained = await drainBackground(Number(message.deadline) || Date.now() + 5000);
                if (drained.state !== 'host' && message.hasExchange) {
                    manager.leaveBackground();
                }
                return drained;
            } catch (error) {
                if (message.hasExchange) {
                    try { manager.leaveBackground(); } catch {}
                }
                throw error;
            }
        }
        case 'bg_end': {
            try { manager?.leaveBackground?.(); } catch {}
            return { ok: true };
        }
        default:
            return { ok: false, error: `Unknown Cordis Node.js worker op: ${message.op}` };
    }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    try {
        const message = JSON.parse(trimmed);
        const reply = await handle(message);
        send(reply);
    } catch (error) {
        send({
            ok: false,
            error: error instanceof Error ? (error.message || String(error)) : String(error),
        });
    }
});
rl.on('close', () => {
    process.exit(0);
});
