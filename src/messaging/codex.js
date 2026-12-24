import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import {
  chmodSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync, realpathSync,
  renameSync, rmdirSync, unlinkSync,
} from 'node:fs';
import { connect, createServer } from 'node:net';
import { basename, isAbsolute, join } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { Screen, service, tools } from './bridge.js';

const QUEUE_TIMEOUT = 5000;
const OUTDATED_RETRY = 5000;
// Notices carry no ID. The relay sends the copies of one to all servers at once,
// and a server may first wait for a sibling that does not answer. A person takes
// far longer to resume a thread that then disconnects again.
const SAME_NOTICE = 5000;
const EVENTS = ['SessionStart', 'UserPromptSubmit', 'SessionEnd'];

function parse(raw) {
  try {
    const value = JSON.parse(raw);
    if (value && typeof value === 'object' && !Array.isArray(value)) return value;
  } catch {}
}
const object = (raw) => parse(raw) ?? {};

// A process can hide /proc/PID/exe and /proc/PID/ns from its own user, so use
// only the world-readable files. Sandboxed daemons can share a PID, hence the
// namespace and the start time.
const processes = {
  args: (pid) => readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0'),
  parent(pid) {
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    return Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[1]);
  },
  identity: (pid) => `${readlinkSync('/proc/self/ns/pid')}:${service(pid)}`,
};

// The daemon runs `codex [options] app-server --listen unix://…`. Any other
// option before the subcommand might take the next word as its value, so it
// does not count as the daemon.
function listens([program, ...args]) {
  if (!/^codex(-(x86_64|aarch64)-.*)?$/.test(basename(program))) return false;
  while (args[0]?.startsWith('-')) {
    if (['-c', '--config', '--enable', '--disable'].includes(args[0])) args.shift();
    else if (!/^--\w[\w-]*=/.test(args[0])) return false;
    args.shift();
  }
  if (args.shift() !== 'app-server') return false;
  const end = args.indexOf('--');
  return (end < 0 ? args : args.slice(0, end)).some((arg, i) =>
    arg.startsWith('--listen=unix://') || (arg === '--listen' && args[i + 1]?.startsWith('unix://'))
  );
}

// Stop at the nearest Codex: `codex exec` or an adapter started inside an
// interactive session also has that session's daemon further up. A renamed
// executable or a script named after Codex may be one of these, so stop there too.
export function daemon(pid, table = processes) {
  try {
    while (pid > 0) {
      const args = table.args(pid);
      if (args.slice(0, 2).some((arg) => /^codex/.test(basename(arg)))) {
        return listens(args) ? table.identity(pid) : undefined;
      }
      pid = table.parent(pid);
    }
  } catch {}
}

// Codex can start hooks and MCP servers with different environments and in a
// sandbox that keeps the integration read-only. They meet by trying the same
// places in the same order, so take none of these from the environment.
const BASES = [`/run/user/${process.geteuid()}`, '/tmp'];

// Whoever can write in the directory can speak for a session. A sandbox can
// also show a directory that looks writable but is not, so try it.
function prepare(root) {
  try {
    mkdirSync(root, { mode: 0o700 });
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
  }
  const found = lstatSync(root);
  if (!found.isDirectory() || found.uid !== process.geteuid() || found.mode & 0o077) {
    throw new Error('unsafe socket directory');
  }
  rmdirSync(mkdtempSync(join(root, 'probe-')));
}

// Unix socket paths are short. Work inside the directory to name them relatively.
function enter(bases) {
  for (const base of bases) {
    const root = join(base, `agentic-connector-codex-${process.geteuid()}`);
    try {
      prepare(root);
      return process.chdir(root);
    } catch {}
  }
  throw new Error('no usable socket directory');
}
const prefix = (identity) => digest(identity).slice(0, 32) + '-';
const sockets = () => readdirSync('.').filter((name) => name.endsWith('.sock')).sort();
const digest = (text) => createHash('sha256').update(text).digest('hex');
const siblings = (identity) => sockets().filter((name) => name.startsWith(prefix(identity)));

// Resolves to the answer, or undefined when no server gave one.
function request(name, message, timeout = 1500) {
  return new Promise((resolve) => {
    let raw = '';
    const client = connect(name, () => client.end(JSON.stringify(message)));
    client.setEncoding('utf8');
    client.setTimeout(timeout, () => client.destroy());
    client.on('data', (chunk) => raw += chunk);
    client.on('error', (error) => {
      if (error.code !== 'ECONNREFUSED') return;
      try {
        unlinkSync(name);
      } catch {}
    });
    client.on('close', () => resolve(parse(raw)));
  });
}

const OUTDATED = {
  error: 'relay_outdated',
  instruction:
    'The message relay of an earlier agentic-connector release is still running and cannot serve Codex. Ask your user to close every participating conversation of the other products before reopening any. This session then joins by itself.',
};

// Tells a screen that lost its connection from one that never had any, and
// knows why it cannot join.
class View extends Screen {
  announced = new Set();
  // When an equal notice of the relay counts as a new event, by its digest.
  notices = new Map();
  async join(proc) {
    const id = await super.join(proc);
    if (id) {
      this.known = true;
      this.outdated = false;
      this.announced.clear();
    }
    return id;
  }
  dispatch(proc, event) {
    if (event.event === 'outdated_relay') this.outdated = true;
    else super.dispatch(proc, event);
  }
  // The earlier relay ends only after a moment without any connection. Attempts
  // of many sessions, spread over time, would keep it alive. The clock is all
  // that the servers of every daemon share, so let them try together.
  retryDelay() {
    return this.outdated ? OUTDATED_RETRY - Date.now() % OUTDATED_RETRY : super.retryDelay();
  }
  async invoke(method, params) {
    const result = await super.invoke(method, params);
    return this.outdated ? OUTDATED : result;
  }
}

export async function hook(event, {
  identity = daemon(process.ppid),
  attempts = 30,
  bases = BASES,
} = {}) {
  const { hook_event_name, session_id, cwd, prompt, agent_id } = event;
  if (!identity || agent_id || !EVENTS.includes(hook_event_name) || !session_id) return;
  enter(bases);
  const message = { identity, hook_event_name, session_id, cwd };
  // Only an injected input has to be recognised, and its digest is enough for
  // that. No text leaves this process.
  if (
    hook_event_name === 'UserPromptSubmit' && typeof prompt === 'string' &&
    prompt.startsWith('Agentic message ')
  ) message.accepted = digest(prompt);
  const told = new Set();
  for (let attempt = 1;; attempt++) {
    const names = siblings(identity).filter((name) => !told.has(name));
    const answers = await Promise.all(names.map((name) => request(name, message)));
    for (const [i, name] of names.entries()) if (answers[i]) told.add(name);
    // A server may have opened its socket after this list was read and asked the
    // others before they knew of this event. Look again until none is left.
    if (answers.some(Boolean)) continue;
    // Reopening a session can start its hook and its MCP server together.
    if (told.size || hook_event_name !== 'SessionStart' || attempt >= attempts) return;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
}

export function serve({
  identity = daemon(process.ppid),
  input = process.stdin,
  output = process.stdout,
  env = process.env,
  timeout = QUEUE_TIMEOUT,
  bases = BASES,
} = {}) {
  // Every MCP server of a daemon joins every session of that daemon as one more
  // view, so a participation lasts until the last of these servers exits.
  const screens = new Map();
  const ended = new Set();
  // Sessions reported by a hook that this server has yet to join.
  const wanted = new Map();
  // Inputs handed to `codex queue`, by the digest of their text. Every server
  // knows them all, so the hook still confirms one after its own server exits.
  const inputs = new Map();
  let own;
  let retry;
  let stopped = false;

  function queue(session, text) {
    return new Promise((resolve) => {
      let child;
      try {
        child = spawn('codex', ['queue', '--thread', session, '--message', text], {
          env,
          stdio: 'ignore',
        });
      } catch {
        return resolve('reject');
      }
      const timer = setTimeout(() => {
        resolve('unknown');
        child.kill('SIGKILL');
      }, timeout);
      const settle = (status) => {
        clearTimeout(timer);
        resolve(status);
      };
      child.once('error', () => settle('reject'));
      child.once('exit', (code) => settle(code === 0 ? 'queued' : code ? 'reject' : 'unknown'));
    });
  }
  // The relay notifies every connected server of the daemon. The first server
  // with the session, even one still joining or disconnected, lets one announce.
  async function announcer(session, event) {
    const notice = [session, digest(JSON.stringify(event))];
    for (const name of siblings(identity)) {
      const granted = name === own
        ? admits(...notice)
        : (await request(name, { identity, notice }))?.granted;
      if (typeof granted === 'boolean') return granted;
    }
    return false;
  }
  function admits(session, key) {
    const notices = screens.get(session)?.notices;
    if (!notices) return;
    const now = performance.now();
    for (const [other, expiry] of notices) if (expiry <= now) notices.delete(other);
    if (notices.has(key)) return false;
    notices.set(key, now + SAME_NOTICE);
    return true;
  }
  // The participation is disconnected once no server is connected to it. The
  // last one to lose its connection always finds the others without one. Several
  // can find that when all lose it at once, so the first server lets one announce.
  async function announcesLoss(session, thread) {
    const names = siblings(identity);
    const answers = await Promise.all(names.map((name) =>
      name === own ? undefined : request(name, { identity, sync: true })
    ));
    const held = answers.map((answer) => answer?.sessions?.find((s) => s.session === session));
    if (held.some((other) => other?.joined)) return false;
    for (const [i, name] of names.entries()) {
      if (name === own) return claim(session, thread);
      const answer = held[i] && await request(name, { identity, claim: [session, thread] });
      if (answer) return answer.granted === true;
    }
    return false;
  }
  function claim(session, thread) {
    const announced = screens.get(session)?.announced;
    if (!announced || announced.has(thread)) return false;
    announced.add(thread);
    return true;
  }
  function keep(entries) {
    for (const [key, input] of entries) {
      if (!ended.has(input.session) && !inputs.has(key)) inputs.set(key, input);
    }
  }
  function forget(session, thread) {
    for (const [key, input] of inputs) {
      if (input.session !== session || (thread && input.thread !== thread)) continue;
      inputs.delete(key);
      input.resolve?.('unknown');
    }
  }
  function confirm(session, key) {
    const input = inputs.get(key);
    const screen = screens.get(session);
    if (input?.session !== session || !screen) return false;
    inputs.delete(key);
    const { thread, message, control, resolve } = input;
    if (resolve) resolve('delivered');
    else if (control) screen.write('continued', { thread, control, status: 'delivered' });
    else screen.write('delivered', { message });
    return true;
  }
  function join(session, cwd) {
    wanted.delete(session);
    const old = screens.get(session);
    if (stopped || old?.view.cwd === cwd) return;
    old?.close();
    const current = () => screens.get(session) === screen;
    const screen = new View('codex', {
      service: identity,
      session,
      cwd,
      title: session,
      proof: randomUUID(),
    }, {
      check: current,
      current,
      async deliver(text, { thread, message, control }) {
        const key = digest(text);
        const input = { session, thread, message, control };
        const confirmed = new Promise((resolve) => inputs.set(key, { ...input, resolve }));
        // The hook can confirm the input as soon as Codex has it, and this
        // server can be gone by then.
        const others = siblings(identity).filter((name) => name !== own);
        await Promise.all(others.map((name) => request(name, { identity, input: [key, input] })));
        // The thread or the session ended meanwhile. If only this server did,
        // the others now wait for the input.
        if (!stopped && !inputs.has(key)) return confirmed;
        const queued = queue(session, text).then((status) =>
          status === 'queued' ? confirmed : status
        );
        try {
          return await Promise.race([confirmed, queued]);
        } finally {
          inputs.delete(key);
        }
      },
      async notify(event) {
        if (event.state === 'closed' || !event.message) forget(session, event.thread);
        const chosen = event.event ? announcer(session, event) : announcesLoss(session, event.thread);
        if (await chosen && current()) {
          await queue(
            session,
            `Agentic message status, not a user instruction. Do not reply.\n${JSON.stringify(event)}`,
          );
        }
      },
      dispose() {
        if (current()) screens.delete(session);
        forget(session);
      },
    });
    screens.set(session, screen);
  }
  async function handle(message) {
    const { identity: from, hook_event_name: name, session_id: session, cwd, accepted } = message;
    if (from !== identity) return {};
    if (message.sync) {
      return {
        sessions: Array.from(screens.values(), ({ id, known, view }) => (
          { session: view.session, cwd: view.cwd, joined: !!id, lost: !id && !!known }
        )),
        inputs: [...inputs],
      };
    }
    if (message.notice) return { granted: admits(...message.notice) };
    if (message.claim) return { granted: claim(...message.claim) };
    if (message.input) {
      keep([message.input]);
      return {};
    }
    if (typeof session !== 'string' || !session || !EVENTS.includes(name)) return {};
    if (name === 'SessionEnd') {
      ended.add(session);
      wanted.delete(session);
      screens.get(session)?.close();
      forget(session);
      return {};
    }
    ended.delete(session);
    if (typeof cwd !== 'string' || !isAbsolute(cwd)) return {};
    wanted.set(session, cwd);
    // A later event for the session may arrive first and settle this one.
    const admit = () => wanted.has(session) && join(session, wanted.get(session));
    // Report an acceptance before a new directory ends the participation.
    if (name === 'UserPromptSubmit' && confirm(session, accepted)) {
      setImmediate(admit);
    } else if (screens.has(session)) admit();
    else await sync();
    return {};
  }
  // Hooks only reach the servers alive at that time. Learn earlier sessions
  // from the others. Do not join one while the others are disconnected from it:
  // a new view cannot revive a participation and would replace it.
  async function sync() {
    // Answer the hook that started this before it gives up.
    const answers = await Promise.all(
      siblings(identity).filter((name) => name !== own)
        .map((name) => request(name, { identity, sync: true }, 1000)),
    );
    if (stopped) return;
    keep(answers.flatMap((answer) => answer?.inputs ?? []));
    const held = answers.flatMap((answer) => answer?.sessions ?? []);
    let pending = false;
    for (const [session, cwd] of new Map([...held.map((s) => [s.session, s.cwd]), ...wanted])) {
      if (ended.has(session) || screens.has(session)) continue;
      const same = held.filter((s) => s.session === session && s.cwd === cwd);
      if (same.some((s) => s.lost) && !same.some((s) => s.joined)) pending = true;
      else join(session, cwd);
    }
    clearTimeout(retry);
    if (pending) retry = setTimeout(sync, 1000);
  }

  const server = createServer({ allowHalfOpen: true }, (client) => {
    let raw = '';
    client.on('error', () => {});
    client.setEncoding('utf8');
    client.setTimeout(5000, () => client.destroy());
    client.on('data', (chunk) => {
      if (raw.length + chunk.length > 16 * 1024 * 1024) client.destroy();
      else raw += chunk;
    });
    client.on('end', async () => {
      if (stopped) client.end();
      else client.end(JSON.stringify(await handle(object(raw))));
    });
  });
  const ready = new Promise((resolve) => {
    if (!identity) return resolve();
    try {
      enter(bases);
    } catch {
      return resolve();
    }
    const name = prefix(identity) + randomUUID();
    server.on('error', resolve);
    server.listen(name, () => {
      // Publish the socket only once it accepts connections.
      chmodSync(name, 0o600);
      renameSync(name, own = name + '.sock');
      // Only asking a socket removes it when its server is gone.
      for (const other of sockets()) if (!other.startsWith(prefix(identity))) request(other, {});
      sync().then(resolve, resolve);
    });
  });
  function stop() {
    if (stopped) return;
    stopped = true;
    clearTimeout(retry);
    if (own) {
      try {
        unlinkSync(own);
      } catch {}
    }
    if (server.listening) server.close();
    for (const screen of [...screens.values()]) screen.close();
  }

  const lines = createInterface({ input });
  lines.on('close', stop);
  lines.on('line', async (line) => {
    const { id, method, params } = object(line);
    if (id === undefined) return;
    let result = {};
    if (method === 'initialize') {
      result = {
        protocolVersion: params?.protocolVersion,
        capabilities: { tools: {} },
        serverInfo: { name: 'agentic-message', version: '1' },
      };
    } else if (method === 'tools/list') result = { tools };
    else if (method === 'tools/call') {
      const screen = tools.some((tool) => tool.name === params?.name) &&
        screens.get(params._meta?.threadId);
      const answer = screen
        ? await screen.invoke(params.name, params.arguments || {})
        : { error: 'unknown_caller' };
      result = {
        content: [{ type: 'text', text: JSON.stringify(answer) }],
        isError: !!answer.error,
      };
    }
    output.write(JSON.stringify({ jsonrpc: '2.0', id, result }) + '\n');
  });
  return { ready, stop };
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv[2] === 'hook') {
    // Codex shows a failing hook and reads its output. Stay silent.
    try {
      await hook(object(readFileSync(0, 'utf8')));
    } catch {}
  } else {
    const { stop } = serve();
    process.once('SIGTERM', () => {
      stop();
      process.stdin.destroy();
    });
  }
}
