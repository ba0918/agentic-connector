import { randomUUID } from 'node:crypto';
import { Screen, service, tools } from './bridge.js';

async function setup(api) {
  if (!api.ui) {
    api.tool.transform((registry) => {
      for (const { name, description, inputSchema } of tools) {
        registry.add({
          name: 'agentic_message_' + name,
          description,
          input: inputSchema,
          output: { type: 'object' },
          async execute(args, ctx) {
            const caller = new Screen('opencode', {
              service: service(process.pid),
              session: ctx.sessionID,
              cwd: api.location.directory,
              caller: true,
            }, {});
            try {
              if (!await caller.ready) return { output: { error: 'not_joined' } };
              return { output: await caller.call(name, args) };
            } finally {
              caller.close();
            }
          },
        });
      }
    });
    return;
  }
  const instance = service((await api.client.server.info()).pid);
  const screens = new Map();
  const visible = () => {
    const current = api.ui.router.current();
    return new Set(
      [
        ...api.ui.tabs.list().map((t) => t.sessionID),
        current.type === 'session' && current.sessionID,
      ].filter(Boolean),
    );
  };
  let active = true, running = false;
  function remove(id) {
    screens.get(id)?.close();
    screens.delete(id);
  }
  async function update(id) {
    const session = await api.client.session.get({ sessionID: id });
    if (!active || !visible().has(id) || session.parentID) return remove(id);
    const cwd = session.location.directory;
    const undo = !!session.revert;
    const old = screens.get(id);
    if (old?.view.cwd === cwd) {
      if (old.view.undo !== undo) {
        old.view.undo = undo;
        await old.call('availability', { undo });
      }
      return;
    }
    remove(id);
    const screen = new Screen('opencode', {
      service: instance,
      session: id,
      cwd,
      title: session.title || id,
      proof: randomUUID(),
      undo,
    }, {
      async check() {
        const current = await api.client.session.get({ sessionID: id });
        return screens.get(id) === screen && visible().has(id) &&
          current.location.directory === cwd && !current.parentID &&
          (current.revert ? 'undo' : true);
      },
      async deliver(text) {
        const accepted = await api.client.session.synthetic({
          sessionID: id,
          text,
          delivery: 'queue',
          description: 'Agentic message',
        });
        return accepted.sessionID === id && accepted.id ? 'delivered' : 'unknown';
      },
      notify(event) {
        api.ui.toast.show({ message: JSON.stringify(event), variant: 'info' });
      },
    });
    screens.set(id, screen);
  }
  async function sync() {
    if (running || !active) return;
    running = true;
    try {
      const ids = visible();
      for (const id of screens.keys()) if (!ids.has(id)) remove(id);
      await Promise.all([...ids].map((id) => update(id).catch(() => remove(id))));
    } finally {
      running = false;
    }
  }
  const timer = setInterval(sync, 250);
  sync();
  const stop = () => {
    active = false;
    clearInterval(timer);
    for (const id of screens.keys()) remove(id);
  };
  api.renderer.once('destroy', stop);
  return stop;
}
export default { id: 'agentic-message', setup };
