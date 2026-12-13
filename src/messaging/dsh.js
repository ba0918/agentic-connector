import { randomUUID } from 'node:crypto';
import { Screen, tools } from './bridge.js';

export const inject = ['webServer', 'tools', 'agents'];
export function apply(ctx) {
  const service = randomUUID();
  const screens = new Map();
  const checks = new Map();
  const inserted = new Set();
  ctx.on('agent/inbox/inserted', ({ message }) => {
    if (message.source?.kind === 'agentic-message') inserted.add(message.id);
  });
  ctx.on('agent/created', ({ agent }) => {
    if (agent.session.header.origin === 'subagent') return;
    for (const { name, inputSchema, description } of tools) {
      const parameters = Object.fromEntries(
        Object.entries(inputSchema.properties).map((
          [k, v],
        ) => [k, { type: v.type, required: true }]),
      );
      agent.ctx.tools.register({
        name: 'agentic_message_' + name,
        description,
        parameters,
        output: { schema: { type: 'string' }, render: (_, text) => [{ type: 'text', text }] },
        async execute(args, exec) {
          const screen = [...screens.values()].find((s) =>
            s.view.session === agent.session.id && !s.closed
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
        if (
          peer?.principal.kind !== 'owner' || req.method !== 'POST' ||
          req.headers['sec-fetch-site'] !== 'same-origin'
        ) {
          res.writeHead(403).end();
          return;
        }
        let body = '';
        for await (const chunk of req) {
          body += chunk;
          if (body.length > 32768) {
            res.writeHead(413).end();
            return;
          }
        }
        let data;
        try {
          data = JSON.parse(body);
        } catch {
          res.writeHead(400).end();
          return;
        }
        const { session, proof, leave, check } = data;
        if (leave) {
          screens.get(leave)?.close();
          screens.delete(leave);
          res.end();
          return;
        }
        if (check) {
          checks.get(check)?.(proof);
          res.end();
          return;
        }
        const agent = ctx.agents.list().find((a) => a.session.id === session);
        if (!agent || agent.session.header.origin === 'subagent' || typeof proof !== 'string') {
          res.writeHead(404).end();
          return;
        }
        const cwd = agent.session.header.cwd;
        const view = { session, proof, cwd, service, title: data.title };
        res.writeHead(200, { 'content-type': 'application/x-ndjson', 'cache-control': 'no-store' });
        res.flushHeaders();
        const screen = new Screen('dsh', view, {
          check() {
            if (
              screens.get(proof) !== screen || res.destroyed ||
              ctx.agents.get(agent.id) !== agent || agent.session.header.cwd !== cwd
            ) return false;
            return new Promise((resolve) => {
              const check = randomUUID();
              const timer = setTimeout(() => {
                checks.delete(check);
                resolve(false);
              }, 5000);
              checks.set(check, (p) => {
                clearTimeout(timer);
                checks.delete(check);
                resolve(p === proof && screens.get(proof) === screen && !res.destroyed);
              });
              res.write(JSON.stringify({ check }) + '\n');
            });
          },
          deliver(text) {
            const id = randomUUID();
            agent.followup({
              role: 'user',
              id,
              content: [{ type: 'text', text }],
              source: { kind: 'agentic-message' },
            });
            return inserted.delete(id) ? 'delivered' : 'unknown';
          },
          notify(notice) {
            res.write(JSON.stringify({ notice }) + '\n');
          },
        });
        screens.set(proof, screen);
        res.once('close', () => {
          if (screens.get(proof) === screen) {
            screen.closed = true;
            screen.proc?.stdin.end();
            screens.delete(proof);
          }
        });
      },
    })
  );
  ctx.effect(() => () => {
    for (const s of screens.values()) s.close();
  });
}
