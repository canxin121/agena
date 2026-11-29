import { createRequire } from 'node:module';
import path from 'node:path';
import readline from 'node:readline';
import { pathToFileURL } from 'node:url';

const protoWrite = process.stdout.write.bind(process.stdout);
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => console.error(...args);

const send = (payload) => protoWrite(`${JSON.stringify(payload)}\n`);

const pendingAgents = new Map();
let nextAgentId = 0;

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let message;
    try {
        message = JSON.parse(trimmed);
    } catch (error) {
        send({ op: 'error', message: `Invalid host message: ${error}` });
        process.exit(1);
        return;
    }
    if (message.op === 'run') {
        void runWorkflow(message);
    } else if (message.op === 'agent_reply') {
        const resolve = pendingAgents.get(message.id);
        if (resolve) {
            pendingAgents.delete(message.id);
            resolve(message.payload);
        }
    }
});

rl.on('close', () => {
    process.exit(0);
});

async function runWorkflow(message) {
    try {
        const requireFromRoot = createRequire(
            pathToFileURL(path.join(process.cwd(), '__agena_workflow__.cjs')).href,
        );
        globalThis.require = requireFromRoot;
        globalThis.__agenaMaxItems = message.maxItems;
        globalThis.__agenaCordis = Boolean(message.isCordis);
        globalThis.args = message.hasArgs ? message.args : undefined;
        globalThis.__agenaLog = (kind, text) => {
            send({ op: 'log', kind: String(kind), message: String(text) });
        };
        globalThis.__agenaAgent = (prompt, optionsJson) =>
            new Promise((resolve) => {
                const id = ++nextAgentId;
                pendingAgents.set(id, resolve);
                send({
                    op: 'agent',
                    id,
                    prompt: String(prompt),
                    options: String(optionsJson ?? '{}'),
                });
            });

        const wrapped = `(async function () { 'use strict';\n${message.prelude}\n${message.combinators}\n${message.script}\n})()`;
        const result = await (0, eval)(wrapped);
        const encoded = result === undefined ? null : JSON.stringify(result);
        send({ op: 'done', json: encoded });
        process.exit(0);
    } catch (error) {
        const text = error instanceof Error ? (error.message || String(error)) : String(error);
        send({ op: 'error', message: text });
        process.exit(1);
    }
}
