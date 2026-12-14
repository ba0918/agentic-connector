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
  const { createRoot, createComputed } = await import('solid-js');
  const screens = new Map();
  const openings = new Map();
  const visible = () => {
    const current = api.ui.router.current();
    return new Set(
      [
        ...api.ui.tabs.list().map((t) => t.sessionID),
        current.type === 'session' && current.sessionID,
      ].filter(Boolean),
    );
  };
  let active = true;
  function remove(id) {
    screens.get(id)?.close();
    screens.delete(id);
    openings.delete(id);
  }
  async function update(id, opening) {
    const session = await api.client.session.get({ sessionID: id });
    if (openings.get(id) !== opening) return;
    if (!active || !visible().has(id) || session.parentID) return remove(id);
    const cwd = session.location.directory;
    const undo = !!(session.revert || api.data.session.get(id)?.revert);
    const old = screens.get(id);
    if (old?.view.cwd === cwd) {
      old.rename(session.title || id);
      if (old.view.undo !== undo) {
        old.view.undo = undo;
        await old.call('availability', { undo });
      }
      return;
    }
    if (old || (opening.cwd && opening.cwd !== cwd)) {
      remove(id);
      openings.set(id, opening = { proof: randomUUID() });
    }
    opening.cwd = cwd;
    const screen = new Screen('opencode', {
      service: instance,
      session: id,
      cwd,
      title: session.title || id,
      proof: opening.proof,
      undo,
    }, {
      current() {
        const row = api.data.session.get(id);
        return screens.get(id) === screen && visible().has(id) &&
          (!row || (!row.parentID && row.location.directory === cwd)) &&
          (row?.revert ? 'undo' : true);
      },
      async check() {
        const current = await api.client.session.get({ sessionID: id });
        if (current.id !== id || current.location.directory !== cwd || current.parentID) {
          return false;
        }
        const visible = this.current();
        return visible === true && current.revert ? 'undo' : visible;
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
  function sync() {
    if (!active) return;
    const ids = visible();
    for (const id of openings.keys()) if (!ids.has(id)) remove(id);
    for (const id of ids) {
      const row = api.data.session.get(id);
      if (row?.parentID) {
        remove(id);
        continue;
      }
      if (
        openings.get(id)?.cwd && row?.location?.directory &&
        row.location.directory !== openings.get(id).cwd
      ) remove(id);
      if (!openings.has(id)) openings.set(id, { proof: randomUUID() });
      const opening = openings.get(id);
      if (opening.running) continue;
      opening.running = true;
      // A failed refresh says nothing about tab lifetime. Keep the channel
      // available for an explicit leave; delivery still requires a fresh check.
      update(id, opening).catch(() => {}).finally(() => opening.running = false);
    }
  }
  const dispose = createRoot((dispose) => {
    createComputed(sync);
    return dispose;
  });
  const timer = setInterval(sync, 250);
  const stop = () => {
    active = false;
    dispose();
    clearInterval(timer);
    for (const id of screens.keys()) remove(id);
  };
  api.renderer.once('destroy', stop);
  return stop;
}
export default { id: 'agentic-message', setup };
