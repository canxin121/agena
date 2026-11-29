import readline from 'node:readline';

const protoWrite = process.stdout.write.bind(process.stdout);
// Keep protocol stdout clean even when user plugin code logs to stdout.
process.stdout.write = process.stderr.write.bind(process.stderr);
console.log = (...args) => console.error(...args);

const send = (payload) => protoWrite(`${JSON.stringify(payload)}\n`);

let bridge = null;

async function drainStep(id, deadlineMs) {
    let ticks = 0;
    while (true) {
        await Promise.resolve();
        const step = bridge.poll(id);
        if (
            step.answer !== undefined ||
            step.error !== undefined ||
            (Array.isArray(step.requests) && step.requests.length > 0)
        ) {
            return step;
        }
        if (Date.now() >= deadlineMs) {
            return { error: 'Claude mod timed out', requests: [] };
        }
        ticks += 1;
        if (ticks <= 8) {
            await new Promise((resolve) => setImmediate(resolve));
        } else {
            await new Promise((resolve) => setTimeout(resolve, 4));
        }
    }
}

async function handle(message) {
    switch (message.op) {
        case 'init': {
            bridge = (0, eval)(message.bridge);
            return { ok: true };
        }
        case 'register': {
            const mod = await import(message.url);
            const hooks = bridge.register(mod, message.url, message.options ?? {});
            return { ok: true, hooks };
        }
        case 'step': {
            for (const closedId of message.closed ?? []) {
                bridge.close(closedId);
            }
            const deadline = Number(message.deadline) || Date.now() + 2000;
            if (message.update.kind === 'begin') {
                bridge.begin({ ...message.update.frame, deadline }, message.update.input);
            } else {
                bridge.resume(message.id, message.update.replies ?? [], deadline);
            }
            const step = await drainStep(message.id, deadline);
            return { ok: true, step };
        }
        default:
            return { ok: false, error: `Unknown Claude mod worker op: ${message.op}` };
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
            error: error instanceof Error ? (error.stack || error.message) : String(error),
        });
    }
});
rl.on('close', () => {
    process.exit(0);
});
