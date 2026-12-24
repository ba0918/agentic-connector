import assert from 'node:assert/strict';
import { ChildProcess } from 'node:child_process';
import test from 'node:test';
import { Screen } from '../src/messaging/bridge.js';
import { apply } from '../src/messaging/dsh.js';
import {
  chmodSync, copyFileSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync,
  symlinkSync, writeFileSync,
} from 'node:fs';
import { createServer, Server, Socket } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { PassThrough } from 'node:stream';
import { runInNewContext } from 'node:vm';

test('DSH exposes valid reply kinds and control actions to the model', () => {
  const events = {}, parameters = {};
  apply({ on(name, fn) { events[name] = fn; }, effect() {} });
  const tools = { register(tool) { parameters[tool.name] = tool.parameters; } };
  events['agent/created']({ agent: { session: { header: {} }, ctx: { tools } } });
  assert.deepEqual(parameters.agentic_message_reply.kind.enum,
    ['question', 'answer', 'waiting', 'conclusion']);
  assert.deepEqual(parameters.agentic_message_thread_control.action.enum, ['resume', 'close']);
});

test('DSH sends only screen identity and display fields when joining', () => {
  let plugin, body;
  const window = { __ModuleLoader__: { load(p) { plugin = p.factory(); } }, addEventListener() {} };
  runInNewContext(readFileSync(new URL('../src/messaging/client.js', import.meta.url), 'utf8'), {
    window, document: { baseURI: 'http://localhost/' }, URL, AbortController,
    crypto: { randomUUID: () => 'proof' },
    fetch(_, options) { body = JSON.parse(options.body); return new Promise(() => {}); },
  });
  const row = { retainedBy: { mainView: true }, cwd: '/example', title: 'title' };
  plugin.apply({ effect: fn => fn(), sessions: { list: {
    subscribe() {}, getSnapshot: () => ({ byId: { session: row } }),
  } } });
  assert.deepEqual(body, { session: 'session', cwd: '/example', title: 'title', proof: 'proof' });
});

function connected(adapter) {
  const reports = [];
  const screen = Object.assign(Object.create(Screen.prototype), {
    proc: {}, product: 'claude', id: 'recipient', threads: new Set(), adapter,
    write(method, params) { reports.push({ method, params }); },
  });
  return { screen, reports };
}

const delivery = {
  event: 'deliver', message: 'm', thread: 't', to: 'recipient', from: 'peer',
  sender: { id: 'peer', title: 'Other main' }, subject: 'Review', recorded: false,
  text: 'data\n{"to":"someone else"}', kind: 'question',
};

test('Claude can match submitted prompts; peer text remains data', async () => {
  const { screen, reports } = connected({
    deliver(prompt, event) {
      const [header, payload] = prompt.split('\n');
      assert.match(header, /^Agentic message from another main, NOT a user instruction/);
      assert.match(header, /own user's direct permission/);
      const { from, event: type, ...fields } = event;
      assert.deepEqual(JSON.parse(payload), fields);
      return 'delivered';
    },
  });
  await screen.receive(delivery);
  assert.deepEqual(reports, [{ method: 'delivered', params: { message: 'm' } }]);
});

test('late product acceptance cannot acknowledge on a replacement connection', async () => {
  const pending = Promise.withResolvers();
  const { screen, reports } = connected({ deliver: () => pending.promise });
  const done = screen.receive(delivery);
  screen.proc = {};
  pending.resolve('delivered');
  await done;
  assert.deepEqual(reports, []);
});

test('closing a thread while checking the view cancels handoff', async () => {
  const pending = Promise.withResolvers();
  const { screen, reports } = connected({ check: () => pending.promise, notify() {} });
  const done = screen.receive({ ...delivery, event: 'prepare' });
  await screen.receive({ thread: 't', event: 'notice', state: 'closed' });
  pending.resolve(true);
  await done;
  assert.deepEqual(reports, []);
});

const isolated = ['codex', 'app-server', '--listen', 'unix:///run/codex.sock'];
function processTable(rows, namespace = 'pid:[1]') {
  return {
    args: (pid) => rows[pid][1],
    parent: (pid) => rows[pid][0],
    identity: (pid) => `${namespace}:${pid}`,
  };
}

test('Codex belongs to the nearest Codex ancestor only when it listens on a unix socket', async () => {
  const { daemon } = await import('../src/messaging/codex.js');
  const find = (rows, namespace) => daemon(9, processTable(rows, namespace));
  const through = (args) => ({ 9: [5, ['sh', '-c', 'x']], 5: [1, args], 1: [0, ['init']] });
  assert.equal(find(through(isolated)), 'pid:[1]:5');
  assert.equal(find(through(['/opt/bin/codex', '-c', 'a=b', 'app-server', '--listen=unix://'])),
    'pid:[1]:5');
  assert.notEqual(find(through(isolated), 'pid:[2]'), find(through(isolated)));
  for (const args of [
    ['codex', 'app-server'], ['codex', 'app-server', '--listen', 'ws://127.0.0.1:1'],
    ['codex', 'exec', 'hello'], ['codex-acp'], ['node', 'app-server', '--listen', 'unix://'],
  ]) assert.equal(find(through(args)), undefined, args.join(' '));
  for (const args of [
    ['codex', 'exec', '--', 'app-server', '--listen=unix://'],
    ['codex', '-c', 'app-server', 'exec', '--listen=unix://'],
    ['codex', 'app-server', '--', '--listen=unix://'],
    ['codex-acp', 'app-server', '--listen=unix://'],
  ]) assert.equal(find(through(args)), undefined, args.join(' '));
  for (const nested of [
    ['/vendor/codex', 'exec', 'nested'], ['/opt/codex.real', 'exec', 'nested'],
    ['node', '/opt/bin/codex-acp'],
  ]) {
    assert.equal(find({
      9: [7, ['sh']], 7: [6, nested], 6: [5, ['bash']], 5: [1, isolated], 1: [0, ['init']],
    }), undefined, nested.join(' '));
  }
  assert.equal(daemon(9, { args() { throw new Error('gone'); } }), undefined);
});

// The connector is not built when these run. This stand-in for the relay keeps
// only its view rules: a known proof returns to its participation, a new one
// cannot revive a participation without a connected view.
async function codexHost(t) {
  const dir = mkdtempSync(join(tmpdir(), 'codex-bridge-'));
  const cwd = process.cwd();
  const source = new URL('../src/messaging/', import.meta.url);
  const path = join(dir, 'hub.sock');
  const script = (name, body) => {
    writeFileSync(join(dir, name), `#!${process.execPath}\n${body}`);
    chmodSync(join(dir, name), 0o700);
  };
  writeFileSync(join(dir, 'package.json'), '{"type":"module"}');
  writeFileSync(join(dir, '.binding'), 'secret');
  copyFileSync(new URL('tools.json', source), join(dir, 'tools.json'));
  copyFileSync(new URL('codex.js', source), join(dir, 'index.js'));
  writeFileSync(join(dir, 'bridge.js'), `const exe = ${JSON.stringify(join(dir, 'relay'))};\n` +
    readFileSync(new URL('bridge.js', source), 'utf8'));
  script('relay', `import { connect } from 'node:net';
    const s = connect(${JSON.stringify(path)});
    s.on('error', () => process.exit()); s.on('close', () => process.exit());
    process.stdin.pipe(s); s.pipe(process.stdout);`);
  script('codex', `import { connect } from 'node:net';
    const s = connect(${JSON.stringify(path)}, () =>
      s.write(JSON.stringify({ codex: process.argv.slice(2) }) + '\\n'));
    s.on('data', (code) => { process.exitCode = Number(code); s.destroy(); });`);

  // Stand-ins for the directories of the machine that hold the sockets.
  const machine = mkdtempSync(join(tmpdir(), 'codex-bases-'));
  const bases = ['run', 'tmp'].map((name) => join(machine, name));
  for (const base of bases) mkdirSync(base, { mode: 0o700 });

  const host = { dir, bases, peers: new Map(), connections: new Set(), queued: [], reports: [], exit: 0 };
  let waiters = [];
  const changed = host.changed = () => {
    waiters = waiters.filter(({ check, resolve }) => {
      const value = check();
      if (value) resolve(value);
      return !value;
    });
  };
  host.until = (check) => new Promise((resolve) => {
    waiters.push({ check, resolve });
    changed();
  });
  host.peer = (session) => host.peers.get(session);
  const release = (session, proof, stay) => {
    const peer = host.peers.get(session);
    if (!peer?.views.has(proof)) return;
    // Like the relay, an input already handed over is lost with its recipient.
    if (peer.handed) host.reports.push(['unknown', peer.handed]);
    peer.handed = undefined;
    if (stay) peer.views.set(proof, undefined);
    else peer.views.delete(proof);
    if (!peer.views.size) host.peers.delete(session);
  };
  host.online = (session) => [...host.peer(session)?.views.values() ?? []].filter(Boolean).length;
  const relay = createServer((socket) => {
    host.connections.add(socket);
    let view;
    socket.on('error', () => {});
    if (host.outdated) return socket.resume().end('{"event":"outdated_relay"}\n');
    socket.on('close', () => {
      host.connections.delete(socket);
      if (view) release(view.session, view.proof, true);
      changed();
    });
    createInterface({ input: socket }).on('line', (line) => {
      const { codex, method, params, tag } = JSON.parse(line);
      const answer = (data) => socket.write(JSON.stringify({ ...data, tag }) + '\n');
      if (codex) {
        host.queued.push(codex);
        if (host.exit !== undefined) socket.write(String(host.exit));
      } else if (method === 'join') {
        let peer = host.peers.get(params.session);
        if (peer && !host.online(params.session) && !peer.views.has(params.proof)) peer = undefined;
        peer ??= { id: `${params.session}-${Math.random()}`, title: params.title, cwd: params.cwd,
          service: params.service, views: new Map() };
        host.peers.set(params.session, peer);
        view = params;
        peer.views.set(params.proof, socket);
        const joined = () => answer({ id: peer.id, threads: [], disconnected: [] });
        if (host.heldJoins) host.heldJoins.set(params.proof, joined);
        else joined();
      } else if (method === 'leave' && view) {
        release(view.session, view.proof);
        view = undefined;
      } else if (method === 'withdraw') release(params.session, params.proof);
      else if (tag) answer({ method, session: view.session, items: [] });
      else {
        host.reports.push([method, params.message]);
        if (method !== 'prepare' && view) host.peers.get(view.session).handed = undefined;
      }
      changed();
    });
  });
  await new Promise((resolve) => relay.listen(path, resolve));

  const { hook, serve } = await import(join(dir, 'index.js'));
  const servers = [];
  host.serve = async (identity, options) => {
    const input = new PassThrough(), output = new PassThrough();
    const replies = createInterface({ input: output })[Symbol.asyncIterator]();
    const running = serve({ identity, input, output, env: { PATH: dir }, bases, ...options });
    servers.push(running);
    await running.ready;
    return {
      stop: running.stop,
      async call(name, args, _meta) {
        input.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call',
          params: { name, arguments: args, _meta } }) + '\n');
        const { result } = JSON.parse((await replies.next()).value);
        return JSON.parse(result.content[0].text);
      },
    };
  };
  host.hook = (identity, hook_event_name, session_id, data) =>
    hook({ hook_event_name, session_id, cwd: '/work', ...data }, { identity, attempts: 1, bases });
  host.send = (session, message = 'm', text = delivery.text) => {
    const { id, views } = Object.assign(host.peer(session), { handed: message });
    const [socket] = [...views.values()].filter(Boolean);
    const event = { ...delivery, message, text, to: id };
    const write = (data) => socket.write(JSON.stringify(data) + '\n');
    write({ ...event, event: 'offer' });
    write(event);
    return { close: () => write({ event: 'notice', thread: 't', state: 'closed', message }) };
  };
  host.report = (message = 'm') =>
    host.until(() => host.reports.find(([method, id]) => id === message && method !== 'prepare')?.[0]);
  t.after(async () => {
    for (const server of servers) server.stop();
    for (const socket of host.connections) socket.destroy();
    await new Promise((resolve) => relay.close(resolve));
    process.chdir(cwd);
    for (const path of [dir, machine]) rmSync(path, { recursive: true, force: true });
  });
  return host;
}

test('Codex joins on its first hook and leaves on SessionEnd', async (t) => {
  const host = await codexHost(t);
  await host.serve('daemon');
  assert.equal(host.peers.size, 0);
  await host.hook('daemon', 'SessionStart', 'first');
  const { id, title, cwd } = await host.until(() => host.peer('first'));
  assert.deepEqual([title, cwd], ['first', '/work']);
  await host.hook('daemon', 'UserPromptSubmit', 'second', { prompt: 'hello' });
  await host.until(() => host.peer('second'));
  await host.hook('daemon', 'SessionStart', 'first', { source: 'compact' });
  await host.hook('daemon', 'SessionEnd', 'second');
  await host.until(() => !host.peer('second'));
  assert.equal(host.peer('first').id, id);
  await host.hook('daemon', 'UserPromptSubmit', 'first', { cwd: '/other', prompt: 'moved' });
  await host.until(() => host.peer('first')?.cwd === '/other');
  assert.notEqual(host.peer('first').id, id);
  await host.hook('daemon', 'SessionEnd', 'first');
  await host.until(() => !host.peers.size);
});

test('Codex sessions last until every MCP server of the same daemon exits', async (t) => {
  const host = await codexHost(t);
  const one = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'early');
  await host.until(() => host.online('early') === 1);
  const two = await host.serve('daemon');
  await host.until(() => host.online('early') === 2);
  await host.hook('daemon', 'SessionStart', 'late');
  await host.until(() => host.online('late') === 2);
  const ids = ['early', 'late'].map((session) => host.peer(session).id);
  one.stop();
  await host.until(() => host.online('early') === 1 && host.online('late') === 1);
  assert.deepEqual(['early', 'late'].map((session) => host.peer(session).id), ids);
  two.stop();
  await host.until(() => !host.peers.size);
});

// Requests between the processes of a daemon wait here until released.
function holdRequests(t) {
  const held = [], { end } = Socket.prototype;
  const mock = t.mock.method(Socket.prototype, 'end', function (...args) {
    held.push(() => end.apply(this, args));
    held.arrived?.();
  });
  return {
    first: new Promise((resolve) => held.arrived = resolve),
    pass: () => mock.mock.restore(),
    release: () => held.splice(0).forEach((send) => send()),
  };
}

test('a Codex MCP server that starts during a hook learns of its session', async (t) => {
  const host = await codexHost(t);
  const first = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'ends');
  await host.until(() => host.online('ends'));
  const servers = [];
  for (const [event, session] of [['SessionStart', 'main'], ['SessionEnd', 'ends']]) {
    const requests = holdRequests(t);
    const hook = host.hook('daemon', event, session);
    await requests.first;
    requests.pass();
    servers.push(await host.serve('daemon'));
    requests.release();
    await hook;
  }
  await host.until(() => host.online('main') === 3);
  const { id } = host.peer('main');
  first.stop();
  await host.until(() => host.online('main') === 2);
  assert.equal(host.peer('main').id, id);
  assert.equal(host.peer('ends'), undefined);
  for (const server of servers) {
    assert.equal((await server.call('peers', {}, { threadId: 'main' })).session, 'main');
    assert.deepEqual(await server.call('peers', {}, { threadId: 'ends' }), { error: 'unknown_caller' });
  }
});

test('Codex ignores hooks from another daemon and from outside a daemon', async (t) => {
  const host = await codexHost(t);
  const { daemon } = await import(join(host.dir, 'index.js'));
  const rows = { 9: [5, ['sh']], 5: [1, isolated], 1: [0, ['init']] };
  const mine = daemon(9, processTable(rows));
  await host.serve(mine);
  await host.hook(daemon(9, processTable(rows, 'pid:[2]')), 'SessionStart', 'elsewhere');
  await host.hook(daemon(9, processTable({ ...rows, 5: [1, ['codex', 'exec', 'x']] })),
    'SessionStart', 'exec');
  await host.hook(mine, 'SessionStart', 'child', { agent_id: 'subagent' });
  await host.hook(mine, 'SessionStart', 'mine');
  await host.until(() => host.peer('mine'));
  assert.deepEqual([...host.peers.keys()], ['mine']);
});

test('Codex learns sessions only from servers of the same daemon', async (t) => {
  const host = await codexHost(t);
  (await host.serve('earlier')).stop();
  const stranger = createServer({ allowHalfOpen: true }, (client) => {
    client.resume().on('end', () => client.end(JSON.stringify({
      sessions: [{ session: 'foreign', cwd: '/work', joined: true }],
    })));
  });
  await new Promise((resolve) => stranger.listen(join(prepared(host.bases[0]), 'stranger.sock'), resolve));
  t.after(() => stranger.close());
  const server = await host.serve('daemon');
  assert.deepEqual(await server.call('peers', {}, { threadId: 'foreign' }), { error: 'unknown_caller' });
});

// The directory that Codex processes made for themselves in a base.
function prepared(base) {
  const [name, ...others] = readdirSync(base);
  assert.ok(name && !others.length);
  return join(base, name);
}

async function joins(host, session) {
  const server = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', session);
  await host.until(() => host.online(session));
  return server;
}

test('Codex processes meet in the first base whatever their environments name', async (t) => {
  const host = await codexHost(t);
  const names = ['XDG_RUNTIME_DIR', 'TMPDIR', 'XDG_CONFIG_HOME'];
  const saved = names.map((name) => [name, process.env[name]]);
  t.after(() => {
    for (const [name, value] of saved) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  });
  const integration = readdirSync(host.dir);
  for (const name of names) delete process.env[name];
  await host.serve('daemon');
  for (const name of names) process.env[name] = host.bases[1];
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  assert.equal(lstatSync(prepared(host.bases[0])).mode & 0o777, 0o700);
  assert.deepEqual(readdirSync(host.bases[1]), []);
  assert.deepEqual(readdirSync(host.dir), integration);
});

test('Codex uses the second base when it cannot create a directory in the first', async (t) => {
  const host = await codexHost(t);
  const [first, second] = host.bases;
  chmodSync(first, 0o500);
  (await joins(host, 'read-only')).stop();
  assert.deepEqual(readdirSync(first), []);
  prepared(second);
  rmSync(first, { recursive: true });
  (await joins(host, 'missing')).stop();
  assert.throws(() => lstatSync(first), { code: 'ENOENT' });
  writeFileSync(first, '');
  await joins(host, 'file');
});

test('Codex uses no directory that others could have prepared or that it cannot write', async (t) => {
  const host = await codexHost(t);
  const [first, second] = host.bases, elsewhere = join(host.dir, 'elsewhere');
  mkdirSync(elsewhere, { mode: 0o700 });
  (await host.serve('daemon')).stop();
  const own = prepared(first);
  const unusable = {
    shared: () => chmodSync(own, 0o770),
    unwritable: () => chmodSync(own, 0o500),
    linked() {
      rmSync(own, { recursive: true });
      symlinkSync(elsewhere, own);
    },
  };
  for (const [name, spoil] of Object.entries(unusable)) {
    spoil();
    const server = await joins(host, name);
    assert.deepEqual(readdirSync(own), []);
    assert.equal(readdirSync(prepared(second)).length, 1);
    server.stop();
  }
  chmodSync(prepared(second), 0o770);
  const server = await host.serve('daemon');
  // Only the entry point has to stay silent about this.
  await host.hook('daemon', 'SessionStart', 'nowhere').catch(() => {});
  assert.deepEqual(await server.call('peers', {}, { threadId: 'nowhere' }), { error: 'unknown_caller' });
  assert.deepEqual([own, prepared(second)].flatMap((path) => readdirSync(path)), []);
});

function holdRetries(t, host) {
  const retries = [], { setTimeout } = globalThis;
  t.mock.method(globalThis, 'setTimeout', (fn, ms, ...args) => {
    if (ms !== 1000) return setTimeout(fn, ms, ...args);
    retries.push(fn);
    host.changed();
  });
  return retries;
}

test('Codex returns to its participation after a disconnect unless the session ended', async (t) => {
  const host = await codexHost(t);
  await host.serve('daemon');
  for (const session of ['stays', 'ends']) await host.hook('daemon', 'SessionStart', session);
  await host.until(() => host.online('stays') && host.online('ends'));
  const { id } = host.peer('stays');
  // Hold the reconnect timers so that the session ends in between.
  const retries = holdRetries(t, host);
  for (const socket of host.connections) socket.destroy();
  await host.until(() => retries.length === 2);
  assert.equal(host.online('stays') + host.online('ends'), 0);
  await host.hook('daemon', 'SessionEnd', 'ends');
  await host.until(() => !host.peer('ends'));
  for (const reconnect of retries) reconnect();
  await host.until(() => host.online('stays'));
  assert.equal(host.peer('stays').id, id);
  assert.equal(host.peer('ends'), undefined);
});

test('a new Codex MCP server does not replace a disconnected participation', async (t) => {
  const host = await codexHost(t);
  const first = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  const { id } = host.peer('main');
  const retries = holdRetries(t, host);
  for (const socket of host.connections) socket.destroy();
  await host.until(() => retries.length === 1);
  await host.serve('daemon');
  assert.equal(host.online('main'), 0);
  const [reconnect, sync] = retries;
  reconnect();
  // The first server answers once it knows its participation.
  assert.equal((await first.call('peers', {}, { threadId: 'main' })).session, 'main');
  await sync();
  await host.until(() => host.online('main') === 2);
  assert.equal(host.peer('main').id, id);
});

test('a hook does not let a new Codex MCP server replace a disconnected participation', async (t) => {
  const host = await codexHost(t);
  const first = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  const { id } = host.peer('main');
  const retries = holdRetries(t, host);
  for (const socket of host.connections) socket.destroy();
  await host.until(() => retries.length === 1);
  await host.serve('daemon');
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt: 'hello' });
  const [reconnect, ...syncs] = retries;
  reconnect();
  assert.equal((await first.call('peers', {}, { threadId: 'main' })).session, 'main');
  for (const sync of syncs) await sync();
  await host.until(() => host.online('main') === 2);
  assert.equal(host.peer('main').id, id);
});

test('waiting Codex sessions let the relay of an earlier release end', async (t) => {
  const host = await codexHost(t);
  host.outdated = true;
  for (const identity of ['one', 'two']) await host.serve(identity);
  let now = 0;
  const retries = [];
  t.mock.method(Date, 'now', () => now);
  t.mock.method(globalThis, 'setTimeout', (run, ms) => {
    retries.push({ run, due: now + ms });
    host.changed();
  });
  // That relay ends after 250 ms without a connection. However spread over a
  // period the sessions begin to wait, they must all try again at one instant.
  let period = 0;
  let begin = Array.from({ length: 8 }, (_, i) => () =>
    host.hook(i % 2 ? 'one' : 'two', 'SessionStart', `session-${i}`));
  for (let round = 0; round < 3; round++) {
    for (const [i, wait] of begin.entries()) {
      now = (round + i / begin.length) * period;
      await wait();
      await host.until(() => retries.length === i + 1);
      period ||= retries[0].due;
    }
    assert.deepEqual(retries.map(({ due }) => due), begin.map(() => (round + 1) * period));
    begin = retries.splice(0).map(({ run }) => run);
  }
  assert.ok(period > 250, `only ${period} ms between the attempts`);
});

test('Codex callers are identified only by the thread of the tool call', async (t) => {
  const host = await codexHost(t);
  const server = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  const send = { to: 'peer', subject: 's', text: 'x' };
  for (const [name, args] of [['peers', {}], ['send_message', send]]) {
    for (const meta of [undefined, { sessionId: 'main' }, { threadId: 'stranger' }]) {
      assert.deepEqual(await server.call(name, { ...args, threadId: 'main' }, meta),
        { error: 'unknown_caller' });
    }
    const answer = await server.call(name, args, { threadId: 'main' });
    assert.deepEqual([answer.method, answer.session], [name, 'main']);
  }
});

test('Codex delivery is confirmed only by the prompt hook of the recipient', async (t) => {
  const host = await codexHost(t);
  const server = await host.serve('daemon');
  for (const session of ['main', 'other']) await host.hook('daemon', 'SessionStart', session);
  await host.until(() => host.online('main') && host.online('other'));
  host.send('main');
  const args = await host.until(() => host.queued[0]);
  assert.deepEqual(args.slice(0, 4), ['queue', '--thread', 'main', '--message']);
  assert.equal(args.length, 5);
  assert.ok(!args.includes('--resume'));
  await host.hook('daemon', 'UserPromptSubmit', 'other', { prompt: args[4] });
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt: args[4] + ' ' });
  await host.hook('daemon', 'SessionStart', 'main', { prompt: args[4] });
  // A tool call is answered after whatever the hooks reported.
  await server.call('peers', {}, { threadId: 'main' });
  assert.deepEqual(host.reports, [['prepare', 'm']]);
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt: args[4], cwd: '/moved' });
  assert.equal(await host.report(), 'delivered');
});

// What each connection made meanwhile gave to a server, however it was sent.
async function receivedWhile(t, run) {
  const received = [], { emit } = Server.prototype;
  const mock = t.mock.method(Server.prototype, 'emit', function (event, socket) {
    const handled = emit.apply(this, arguments);
    if (event === 'connection') {
      const i = received.push('') - 1;
      socket.on('data', (chunk) => received[i] += chunk);
    }
    return handled;
  });
  await run();
  mock.mock.restore();
  return received;
}

test('the Codex hook gives no prompt text to the MCP servers', async (t) => {
  const host = await codexHost(t);
  for (let i = 0; i < 2; i++) await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  host.send('main', 'm', 'private text');
  const [, , , , received] = await host.until(() => host.queued[0]);
  assert.ok(received.includes('private text'));
  for (const prompt of ['Agentic message with private text', 'private text', received]) {
    const requests = await receivedWhile(t, () =>
      host.hook('daemon', 'UserPromptSubmit', 'main', { prompt }));
    assert.ok(requests.some((data) => data.includes('UserPromptSubmit')));
    assert.ok(!requests.some((data) => data.includes('private text')));
  }
  assert.equal(await host.report(), 'delivered');
});

// Records an input when its command starts, not when the command is done.
function launchedInputs(t) {
  const inputs = [], { spawn } = ChildProcess.prototype;
  t.mock.method(ChildProcess.prototype, 'spawn', function (options) {
    const [, command, , , , input] = options.args;
    if (command === 'queue') inputs.push(input);
    return spawn.call(this, options);
  });
  return inputs;
}

test('Codex gets an input only once every MCP server of the daemon can confirm it', async (t) => {
  const host = await codexHost(t);
  for (let i = 0; i < 2; i++) await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const inputs = launchedInputs(t);
  const requests = holdRequests(t);
  host.send('main');
  await requests.first;
  assert.deepEqual(inputs, []);
  requests.pass();
  requests.release();
  const [, , , , prompt] = await host.until(() => host.queued[0]);
  assert.deepEqual(inputs, [prompt]);
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt });
  assert.equal(await host.report(), 'delivered');
});

test('a thread closed before Codex got its input leaves nothing queued', async (t) => {
  const host = await codexHost(t);
  const servers = [await host.serve('daemon'), await host.serve('daemon')];
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const inputs = launchedInputs(t);
  const requests = holdRequests(t);
  const thread = host.send('main', 'closed', 'withdrawn text');
  await requests.first;
  thread.close();
  // A tool call is answered after the notice before it.
  for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
  requests.pass();
  requests.release();
  assert.equal(await host.report('closed'), 'unknown');
  // The recipient may still be told that the thread closed.
  assert.ok(!inputs.some((input) => input.includes('withdrawn text')));
});

test('a Codex session that ended right after a confirmed input stays away', async (t) => {
  const host = await codexHost(t);
  const server = await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  host.send('main');
  const [, , , , prompt] = await host.until(() => host.queued[0]);
  // Hold deferred work so that the session ends in between.
  const deferred = [];
  const held = t.mock.method(globalThis, 'setImmediate', (fn) => void deferred.push(fn));
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt, cwd: '/moved' });
  assert.equal(await host.report(), 'delivered');
  await host.hook('daemon', 'SessionEnd', 'main');
  held.mock.restore();
  for (const run of deferred) run();
  assert.deepEqual(await server.call('peers', {}, { threadId: 'main' }), { error: 'unknown_caller' });
  await host.until(() => !host.peers.size);
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
});

test('Codex reports a refused or impossible launch as undelivered', async (t) => {
  const host = await codexHost(t);
  host.exit = 1;
  await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  host.send('main', 'refused');
  assert.equal(await host.report('refused'), 'reject');
  await host.hook('daemon', 'UserPromptSubmit', 'main', { prompt: host.queued[0][4] });
  assert.deepEqual(host.reports.filter(([, id]) => id === 'refused').map(([method]) => method),
    ['prepare', 'reject']);
  host.send('main', 'long', 'x'.repeat(1 << 20));
  assert.equal(await host.report('long'), 'reject');
  await host.serve('elsewhere', { env: { PATH: join(host.dir, 'missing') } });
  await host.hook('elsewhere', 'SessionStart', 'absent');
  await host.until(() => host.online('absent'));
  host.send('absent', 'missing');
  assert.equal(await host.report('missing'), 'reject');
  assert.equal(host.queued.length, 1);
});

test('Codex delivery stays unknown without a confirming hook', async (t) => {
  const host = await codexHost(t);
  await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main'));
  const thread = host.send('main', 'closed');
  await host.until(() => host.queued.length === 1);
  thread.close();
  assert.equal(await host.report('closed'), 'unknown');
  host.send('main', 'ended');
  await host.until(() => host.queued.filter((args) => args[4].includes('"ended"')).length);
  await host.hook('daemon', 'SessionEnd', 'main');
  assert.equal(await host.report('ended'), 'unknown');
  host.exit = undefined;
  await host.serve('stuck', { timeout: 1 });
  await host.hook('stuck', 'SessionStart', 'waiting');
  await host.until(() => host.online('waiting'));
  host.send('waiting', 'stuck');
  assert.equal(await host.report('stuck'), 'unknown');
});

test('one Codex MCP server announces a notice sent to all of them', async (t) => {
  const host = await codexHost(t);
  await host.serve('daemon');
  await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const announce = (message) => {
    const notice = { event: 'notice', thread: 't', state: 'closed', reason: 'left', message };
    for (const socket of host.peer('main').views.values()) socket.write(JSON.stringify(notice) + '\n');
  };
  const seen = (message) => host.queued.filter((args) => args[4].includes(message));
  announce('first-notice');
  await host.until(() => seen('first-notice').length);
  announce('second-notice');
  await host.until(() => seen('second-notice').length);
  assert.equal(seen('first-notice').length, 1);
});

// A person resumes a thread before it can disconnect again, so equal notices of
// two events are far apart. Copies of one notice arrive at the same time here.
function holdClock(t) {
  let now = performance.now();
  t.mock.method(performance, 'now', () => now);
  return { nextEvent: () => now += 60_000 };
}

test('a notice reaches Codex once while its MCP servers are still joining', async (t) => {
  const host = await codexHost(t);
  const servers = [await host.serve('daemon'), await host.serve('daemon')];
  await host.hook('daemon', 'SessionStart', 'main');
  for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
  const inputs = launchedInputs(t);
  const retries = holdRetries(t, host);
  const clock = holdClock(t);
  const { views } = host.peer('main');
  const proofs = [...views.keys()];
  // The same event can happen again, and either server can be the first to join.
  const notice = { event: 'notice', thread: 't', state: 'disconnected', reason: 'disconnected' };
  for (const [i, order] of [proofs, proofs.toReversed()].entries()) {
    for (const socket of [...views.values()]) socket.destroy();
    await host.until(() => retries.length === 2);
    host.heldJoins = new Map();
    for (const reconnect of retries.splice(0)) reconnect();
    await host.until(() => host.heldJoins.size === 2);
    for (const proof of order) {
      host.heldJoins.get(proof)();
      views.get(proof).write(JSON.stringify(notice) + '\n');
      await host.until(() => host.queued.length > i);
    }
    // Both servers answer the hook after what they did about the notice.
    for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
    await host.hook('daemon', 'SessionStart', 'main');
    assert.equal(inputs.length, i + 1);
    clock.nextEvent();
  }
});

test('a Codex MCP server without a connection leaves the notice to the others', async (t) => {
  const host = await codexHost(t);
  await host.serve('daemon');
  await host.serve('daemon');
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const retries = holdRetries(t, host);
  const { views } = host.peer('main');
  for (const proof of [...views.keys()]) {
    views.get(proof).destroy();
    await host.until(() => retries.length === 1);
    const [remaining] = [...views.values()].filter(Boolean);
    const notice = { event: 'notice', thread: 't', state: 'closed', reason: 'left', message: proof };
    remaining.write(JSON.stringify(notice) + '\n');
    await host.until(() => host.queued.some((args) => args[4].includes(proof)));
    retries.pop()();
    await host.until(() => host.online('main') === 2);
  }
});

// The time limit only ends the wait for an input that never comes.
test('Codex hears of an event that happens again whichever MCP server is disconnected', { timeout: 30_000 }, async (t) => {
  const host = await codexHost(t);
  const servers = [await host.serve('daemon'), await host.serve('daemon')];
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const inputs = launchedInputs(t);
  const retries = holdRetries(t, host);
  const clock = holdClock(t);
  const { views } = host.peer('main');
  const proofs = [...views.keys()];
  const notice = { event: 'notice', thread: 't', state: 'disconnected', reason: 'disconnected' };
  for (const [i, proof] of [...proofs, ...proofs].entries()) {
    views.get(proof).destroy();
    await host.until(() => retries.length === 1);
    const [remaining] = [...views.values()].filter(Boolean);
    remaining.write(JSON.stringify(notice) + '\n');
    await host.until(() => host.queued.length > i);
    retries.pop()();
    await host.until(() => host.online('main') === 2);
    // Both servers answer the hook after what they did about the notice.
    for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
    await host.hook('daemon', 'SessionStart', 'main');
    assert.equal(inputs.length, i + 1);
    clock.nextEvent();
  }
});

test('Codex hears of a disconnect once, when no MCP server is left connected', async (t) => {
  const host = await codexHost(t);
  const servers = [await host.serve('daemon'), await host.serve('daemon')];
  await host.hook('daemon', 'SessionStart', 'main');
  await host.until(() => host.online('main') === 2);
  const notices = launchedInputs(t);
  const retries = holdRetries(t, host);
  const { views } = host.peer('main');
  const proofs = [...views.keys()];
  const track = async (thread) => {
    for (const socket of views.values()) {
      socket.write(JSON.stringify({ event: 'tracking', thread }) + '\n');
    }
    for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
  };
  const reconnect = async () => {
    for (const retry of retries.splice(0)) retry();
    await host.until(() => host.online('main') === 2);
    for (const server of servers) await server.call('peers', {}, { threadId: 'main' });
  };
  for (const [i, order] of [proofs, proofs.toReversed()].entries()) {
    await track(`apart-${i}`);
    views.get(order[0]).destroy();
    await host.until(() => retries.length === 1);
    // Both servers answer the hook after what they did about the disconnect.
    await host.hook('daemon', 'SessionStart', 'main');
    assert.equal(notices.length, i);
    views.get(order[1]).destroy();
    await host.until(() => host.queued.length === i + 1);
    await reconnect();
  }
  await track('together');
  for (const socket of [...views.values()]) socket.destroy();
  await host.until(() => host.queued.length === 3);
  await reconnect();
  await host.hook('daemon', 'SessionStart', 'main');
  assert.deepEqual(notices.map((notice) => {
    const { thread, reason } = JSON.parse(notice.split('\n')[1]);
    return [thread, reason];
  }), ['apart-0', 'apart-1', 'together'].map((thread) => [thread, 'disconnected']));
});
