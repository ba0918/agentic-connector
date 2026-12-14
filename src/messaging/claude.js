import { createHash, randomUUID } from 'node:crypto';
import { connect, createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { chmodSync, lstatSync, mkdirSync, readFileSync, unlinkSync } from 'node:fs';
import { Screen, service, tools } from './bridge.js';

const inbox = process.env.CLAUDE_CODE_MESSAGING_SOCKET;
const token = process.env.CLAUDE_CODE_MESSAGING_TOKEN;
const root = new URL('./runtime/', import.meta.url);
mkdirSync(root, { recursive: true, mode: 0o700 });
process.chdir(fileURLToPath(root));
const socket = createHash('sha256').update(`${inbox}:${token}`).digest('hex') + '.sock';
function object(raw) {
  try {
    const value = JSON.parse(raw);
    if (value && typeof value === 'object' && !Array.isArray(value)) return value;
  } catch {}
  return {};
}
if (process.argv[2] === 'hook') {
  const event = object(readFileSync(0, 'utf8'));
  if (inbox && token && event.session_id) {
    const client = connect(socket, () => client.end(JSON.stringify(event)));
    client.on('error', () => {});
    // PreToolUse must wait for the server's FIN after it registers the call.
    // Claude bounds the hook itself; a shorter local timeout races tools/call.
    if (event.hook_event_name !== 'PreToolUse') client.setTimeout(2000, () => client.destroy());
  }
} else {
  const pending = new Map();
  const controls = new Map();
  const calls = new Map();
  let screen;
  let ended;
  const pid = process.ppid;
  const state = () => {
    const dir = process.env.CLAUDE_CONFIG_DIR || process.env.HOME + '/.claude';
    try {
      return object(readFileSync(`${dir}/sessions/${pid}.json`));
    } catch {
      return {};
    }
  };
  const write = (text) =>
    new Promise((resolve) => {
      let started = false;
      const s = connect(inbox, () => {
        started = true;
        s.end(
          JSON.stringify({ type: 'user', message: { role: 'user', content: text } }) + '\n',
          (error) => resolve(error ? 'unknown' : 'written'),
        );
      });
      s.on('error', () => resolve(started ? 'unknown' : 'reject'));
    });
  function forgetPending() {
    for (const resolve of pending.values()) resolve('unknown');
    pending.clear();
  }
  function retire() {
    screen?.close();
    screen = undefined;
    calls.clear();
    forgetPending();
  }
  function refresh() {
    if (!server.listening) return;
    const data = state();
    if (
      !token || !inbox || data.kind !== 'interactive' || data.messagingSocketPath !== inbox ||
      !data.sessionId || ended === data.sessionId || typeof data.cwd !== 'string'
    ) return retire();
    if (screen?.view.session === data.sessionId && screen.view.cwd === data.cwd) {
      return screen.rename(data.name || data.sessionId);
    }
    retire();
    const view = {
      service: service(pid),
      session: data.sessionId,
      cwd: data.cwd,
      title: data.name || data.sessionId,
      proof: randomUUID(),
    };
    screen = new Screen('claude', view, {
      dispose: forgetPending,
      check() {
        const current = state();
        return current.kind === 'interactive' && current.sessionId === view.session &&
          current.cwd === view.cwd &&
          current.messagingSocketPath === inbox;
      },
      current() {
        return this.check();
      },
      async deliver(text, event) {
        const message = event.control ?? event.message;
        if (event.control) controls.set(event.thread, message);
        const ack = new Promise((resolve) => pending.set(message, resolve));
        try {
          const result = await write(text);
          return result === 'written' ? await ack : result;
        } finally {
          pending.delete(message);
          if (event.control) controls.delete(event.thread);
        }
      },
      notify(event) {
        if (event.reason === 'disconnected' && !event.message) forgetPending();
        if (event.state === 'closed') {
          pending.get(event.message)?.('unknown');
          pending.get(controls.get(event.thread))?.('unknown');
        }
        if (!this.current()) return;
        write(`Agentic message status, not a user request. ${JSON.stringify(event)}`).catch(
          () => {},
        );
      },
    });
  }
  const server = createServer((client) => {
    client.on('error', () => {});
    client.setTimeout(5000, () => client.destroy());
    let raw = '';
    client.setEncoding('utf8');
    client.on('data', (chunk) => {
      if (raw.length + chunk.length > 16 * 1024 * 1024) client.destroy();
      else raw += chunk;
    });
    client.on('end', () => {
      const e = object(raw);
      if (e.hook_event_name === 'SessionStart') {
        ended = undefined;
        refresh();
      }
      if (!screen || e.session_id !== screen.view.session) return;
      if (e.hook_event_name === 'SessionEnd') {
        ended = e.session_id;
        retire();
      } else if (
        e.hook_event_name === 'PreToolUse' && !e.agent_id && typeof e.tool_use_id === 'string'
      ) {
        calls.set(e.tool_use_id, e.tool_name);
      } else if (
        e.hook_event_name === 'UserPromptSubmit' &&
        typeof e.prompt === 'string' &&
        (e.prompt.startsWith('Agentic message from another main,') ||
          e.prompt.startsWith('Agentic message control,'))
      ) {
        try {
          const data = JSON.parse(e.prompt.slice(e.prompt.indexOf('\n') + 1));
          const { to } = data;
          const message = data.control ?? data.message;
          if (to === screen.id) {
            pending.get(message)?.('delivered');
            pending.delete(message);
          }
        } catch {}
      }
    });
  });
  let stopped = false;
  let checked = false;
  server.on('error', (error) => {
    if (error.code !== 'EADDRINUSE' || checked || stopped) return;
    checked = true;
    const before = lstatSync(socket, { throwIfNoEntry: false });
    if (!before?.isSocket() || before.uid !== process.getuid()) return;
    const probe = connect(socket, () => probe.destroy());
    probe.on('error', (err) => {
      if (err.code !== 'ECONNREFUSED' || stopped) return;
      const after = lstatSync(socket, { throwIfNoEntry: false });
      if (after?.ino !== before.ino || after.dev !== before.dev) return;
      try {
        unlinkSync(socket);
      } catch {
        return;
      }
      server.listen(socket);
    });
  });
  if (inbox && token) {
    server.on('listening', () => {
      chmodSync(socket, 0o600);
      refresh();
    });
    server.listen(socket);
  }
  const timer = setInterval(refresh, 1000);
  const input = createInterface({ input: process.stdin });
  input.on('line', async (line) => {
    const { method, params, id } = object(line);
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
      const key = params?._meta?.['claudecode/toolUseId'];
      const allowed = key && tools.some((t) => t.name === params.name) &&
        calls.get(key) === 'mcp__agentic-message__' + params.name;
      calls.delete(key);
      const answer = allowed && screen
        ? await screen.invoke(params.name, params.arguments || {})
        : { error: 'unknown_caller' };
      result = {
        content: [{ type: 'text', text: JSON.stringify(answer) }],
        isError: !!answer.error,
      };
    }
    console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
  });
  input.on('close', () => {
    clearInterval(timer);
    stopped = true;
    retire();
    if (server.listening) server.close();
  });
}
