import { randomUUID } from 'node:crypto';
import { Screen, tools } from './bridge.js';

export const inject = ['webServer', 'tools', 'agents'];
export function apply(ctx) {
  const service = randomUUID();
  const screens = new Map();
  const detached = new Map();
  function forget(proof, leave) {
    const old = detached.get(proof);
    if (!old) return;
    clearTimeout(old.timer);
    detached.delete(proof);
    if (leave) old.screen.withdraw();
  }
  const checks = new Map();
  const pendingInsertions = new Set();
  const retired = new WeakSet();
  function retire(agent) {
    retired.add(agent);
    for (const screen of screens.values()) {
      if (screen.adapter.agent === agent) screen.close();
    }
    for (const [proof, old] of detached) {
      if (old.screen.adapter.agent === agent) forget(proof, true);
    }
  }
  ctx.on('agent/disposed', ({ agent }) => retire(agent));
  ctx.on('agent/inbox/inserted', ({ message }) => {
    if (message.source?.kind === 'agentic-message') pendingInsertions.delete(message.id);
  });
  ctx.on('agent/created', ({ agent }) => {
    if (agent.session.header.origin === 'subagent') return;
    for (const screen of [...screens.values(), ...Array.from(detached.values(), (v) => v.screen)]) {
      if (screen.view.session === agent.session.id && screen.adapter.agent !== agent) {
        retire(screen.adapter.agent);
      }
    }
    for (const { name, inputSchema, description } of tools) {
      const parameters = Object.fromEntries(
        Object.entries(inputSchema.properties).map((
          [k, v],
        ) => [k, { type: v.type, required: true, ...(v.enum && { enum: v.enum }) }]),
      );
      agent.ctx.tools.register({
        name: 'agentic_message_' + name,
        description,
        parameters,
        output: { schema: { type: 'string' }, render: (_, text) => [{ type: 'text', text }] },
        async execute(args, exec) {
          const screen = [...screens.values()].find((s) =>
            s.adapter.agent === agent && s.adapter.current()
          );
          if (!screen || exec.agent !== agent || ctx.agents.get(agent.id) !== agent) {
            return '{"error":"not_joined"}';
          }
          return JSON.stringify(await screen.invoke(name, args));
        },
      });
    }
  });
  ctx.effect(() =>
    ctx.webServer.register({
      kind: 'exact',
      path: '/agentic-message',
      auth: 'required',
      async handler(req, res, peer) {
        if (res.destroyed || res.writableEnded) return;
        if (
          peer?.principal?.kind !== 'owner' || req.method !== 'POST' ||
          req.headers['sec-fetch-site'] !== 'same-origin'
        ) {
          res.writeHead(403).end();
          return;
        }
        let body = '';
        try {
          for await (const chunk of req) {
            if (res.destroyed || res.writableEnded) return;
            body += chunk;
            if (body.length > 32768) {
              res.writeHead(413).end();
              return;
            }
          }
        } catch {
          if (!res.destroyed && !res.writableEnded) res.writeHead(400).end();
          return;
        }
        if (res.destroyed || res.writableEnded) return;
        let data;
        try {
          data = JSON.parse(body);
        } catch {
          res.writeHead(400).end();
          return;
        }
        if (!data || typeof data !== 'object' || Array.isArray(data)) {
          res.writeHead(400).end();
          return;
        }
        const { session, proof, leave, check } = data;
        if (
          typeof data.rename === 'string' && typeof data.title === 'string' &&
          Object.keys(data).length === 2
        ) {
          screens.get(data.rename)?.rename(data.title);
          res.end();
          return;
        }
        if (typeof leave === 'string' && leave && Object.keys(data).length === 1) {
          screens.get(leave)?.close();
          forget(leave, true);
          res.end();
          return;
        }
        if (
          typeof check === 'string' && check && typeof proof === 'string' && proof &&
          Object.keys(data).length === 2
        ) {
          checks.get(check)?.(proof);
          res.end();
          return;
        }
        if (
          check !== undefined || leave !== undefined || typeof session !== 'string' || !session ||
          typeof proof !== 'string' || !proof ||
          (data.title !== undefined && typeof data.title !== 'string')
        ) {
          res.writeHead(400).end();
          return;
        }
        if (screens.has(proof)) {
          res.writeHead(409).end();
          return;
        }
        const agent = ctx.agents.list().find((a) => a.session.id === session && !retired.has(a));
        if (
          !agent || agent.session.header.origin === 'subagent' ||
          ctx.agents.get(agent.id) !== agent ||
          (data.cwd !== undefined && agent.session.header.cwd !== data.cwd)
        ) {
          res.writeHead(404).end();
          return;
        }
        const cwd = agent.session.header.cwd;
        const view = { session, proof, cwd, service, title: data.title || session };
        res.writeHead(200, { 'content-type': 'application/x-ndjson', 'cache-control': 'no-store' });
        res.flushHeaders();
        const activeChecks = new Set();
        forget(proof, false);
        const screen = new Screen('dsh', view, {
          agent,
          current() {
            return screens.get(proof) === screen && !screen.closed && !res.destroyed &&
              !res.writableEnded &&
              ctx.agents.get(agent.id) === agent && agent.session.id === session &&
              agent.session.header.cwd === cwd &&
              agent.session.header.origin !== 'subagent';
          },
          check() {
            if (!this.current()) return false;
            return new Promise((resolve) => {
              const check = randomUUID();
              activeChecks.add(check);
              const timer = setTimeout(() => checks.get(check)?.(), 5000);
              checks.set(check, (p) => {
                clearTimeout(timer);
                checks.delete(check);
                activeChecks.delete(check);
                resolve(p === proof && this.current());
              });
              res.write(JSON.stringify({ check }) + '\n');
            });
          },
          deliver(text) {
            if (!this.current()) return 'reject';
            const id = randomUUID();
            pendingInsertions.add(id);
            try {
              agent.followup({
                role: 'user',
                id,
                content: [{ type: 'text', text }],
                source: { kind: 'agentic-message' },
              });
              return pendingInsertions.has(id) ? 'unknown' : 'delivered';
            } finally {
              pendingInsertions.delete(id);
            }
          },
          notify(notice) {
            if (this.current()) res.write(JSON.stringify({ notice }) + '\n');
          },
          dispose() {
            if (screens.get(proof) === screen) screens.delete(proof);
            for (const check of activeChecks) checks.get(check)?.();
            if (!res.destroyed && !res.writableEnded) {
              res.end(JSON.stringify({ closed: !retired.has(agent) }) + '\n');
            }
          },
        });
        screens.set(proof, screen);
        const disconnect = () => {
          if (screen.closed) return;
          const timer = setTimeout(() => forget(proof, false), 300000);
          timer.unref();
          detached.set(proof, { screen, timer });
          screen.close(false);
        };
        res.once('close', disconnect);
        res.once('error', disconnect);
      },
    })
  );
  ctx.effect(() => () => {
    for (const s of screens.values()) s.close();
    for (const proof of detached.keys()) forget(proof, true);
  });
}
