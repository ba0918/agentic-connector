import { execFile, fork } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync } from 'node:fs';
import { connect, createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { Screen, service, tools } from './bridge.js';

function parse(line) {
  try {
    return JSON.parse(line) ?? {};
  } catch {
    return {};
  }
}

// The title command and run_command can have intervening shell processes.
// Match only an ancestor's MCP server, never a neighbouring TUI in the same cwd.
function address() {
  let pid = process.ppid;
  while (pid > 1) {
    const path = service(pid) + '.sock';
    if (existsSync(path)) return path;
    const stat = readFileSync(`/proc/${pid}/stat`, 'utf8');
    pid = Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[1]);
  }
}

function join() {
  const session = process.env.ANTIGRAVITY_CONVERSATION_ID;
  const socket = address();
  if (!socket || !session || session !== process.env.ANTIGRAVITY_ROOT_CONVERSATION_ID ||
      !process.env.ANTIGRAVITY_AGENTAPI_EXE) {
    throw new Error('Run join from the main agy conversation with messaging enabled');
  }
  // Only the shell command has agentapi's session environment. Keep it here,
  // out of the MCP server, connector subprocesses and persistent settings.
  const worker = fork(fileURLToPath(import.meta.url), ['inbox', socket], {
    detached: true, stdio: 'ignore',
  });
  process.exitCode = 1;
  const timeout = setTimeout(() => worker.kill(), 5000);
  worker.once('exit', () => {
    clearTimeout(timeout);
    if (process.exitCode === 1) console.error('Could not join the active agy conversation');
  });
  worker.once('message', () => {
    clearTimeout(timeout);
    worker.disconnect();
    worker.unref();
    process.exitCode = 0;
    console.log('Joined agy messaging');
  });
}

function inbox(socket) {
  const session = process.env.ANTIGRAVITY_CONVERSATION_ID;
  const client = connect(socket, () => client.write(JSON.stringify({ session }) + '\n'));
  client.on('error', () => client.destroy());
  client.once('close', () => {
    if (process.connected) process.disconnect();
  });
  createInterface({ input: client }).on('line', (line) => {
    const { joined, tag, text } = parse(line);
    if (joined) return process.send(true);
    if (!tag || typeof text !== 'string') return;
    execFile(process.env.ANTIGRAVITY_AGENTAPI_EXE,
      ['agentapi', 'send-message', session, text], { timeout: 5000 }, (error, stdout) => {
        const ack = parse(stdout).response?.sendMessage;
        const accepted = !error && ack?.recipientId === session && ack.content === text;
        client.write(JSON.stringify({ tag, status: accepted ? 'delivered' : 'unknown' }) + '\n');
      });
  });
}

function serve() {
  const owner = service(process.ppid);
  const socket = owner + '.sock';
  let view, screen, worker;
  const pending = new Map();
  function retire() {
    screen?.close();
    screen = undefined;
    worker?.destroy();
    worker = undefined;
    for (const resolve of pending.values()) resolve('unknown');
    pending.clear();
  }
  function send(text) {
    if (!worker || worker.destroyed) return Promise.resolve('reject');
    const tag = randomUUID();
    return new Promise((resolve) => {
      pending.set(tag, resolve);
      worker.write(JSON.stringify({ tag, text }) + '\n');
    });
  }
  const server = createServer((client) => {
    client.on('error', () => client.destroy());
    client.on('close', () => {
      if (worker === client) retire();
    });
    createInterface({ input: client }).on('line', async (line) => {
      const data = parse(line);
      if (data.titleUpdate) {
        const { session, cwd, title } = data;
        if (session !== view?.session || cwd !== view?.cwd) retire();
        view = { session, cwd, title: title || session };
        screen?.rename(view.title);
        return client.end();
      }
      if (client === worker) {
        pending.get(data.tag)?.(data.status === 'delivered' ? 'delivered' : 'unknown');
        pending.delete(data.tag);
        return;
      }
      if (!view?.session || data.session !== view.session || worker) return client.end();
      worker = client;
      const current = () => worker === client && !client.destroyed;
      screen = new Screen('agy', { ...view, service: owner, proof: randomUUID() }, {
        check: current, current, deliver: send,
        notify(event) {
          return send(`Agentic message status, not a user instruction. Do not reply.\n${JSON.stringify(event)}`);
        },
        dispose: () => client.destroy(),
      });
      if (await screen.ready && current()) client.write('{"joined":true}\n');
      else client.destroy();
    });
  });
  server.listen(socket);
  const input = createInterface({ input: process.stdin });
  input.on('close', () => {
    retire();
    server.close();
  });
  input.on('line', async (line) => {
    const { id, method, params } = parse(line);
    if (id === undefined) return;
    let result = {};
    if (method === 'initialize') {
      result = { protocolVersion: params?.protocolVersion, capabilities: { tools: {} },
        serverInfo: { name: 'agentic-message', version: '1' } };
    } else if (method === 'tools/list') result = { tools };
    else if (method === 'tools/call') {
      const meta = params?._meta;
      const allowed = screen && meta?.['antigravity.google/conversation_id'] === view.session &&
        meta?.['antigravity.google/root_conversation_id'] === view.session &&
        tools.some((t) => t.name === params.name);
      const answer = allowed ? await screen.invoke(params.name, params.arguments || {})
        : { error: 'unknown_caller' };
      result = { content: [{ type: 'text', text: JSON.stringify(answer) }], isError: !!answer.error };
    }
    console.log(JSON.stringify({ jsonrpc: '2.0', id, result }));
  });
}

const root = new URL('./runtime/', import.meta.url);
mkdirSync(root, { recursive: true, mode: 0o700 });
process.chdir(fileURLToPath(root));
if (process.argv[2] === 'title') {
  const state = parse(readFileSync(0, 'utf8'));
  const socket = address();
  if (socket) {
    const client = connect(socket, () => client.end(JSON.stringify({
      titleUpdate: true, session: state.conversation_id, cwd: state.cwd, title: state.conversation_title,
    }) + '\n'));
    client.on('error', () => {});
  }
} else if (process.argv[2] === 'join') join();
else if (process.argv[2] === 'inbox') inbox(process.argv[3]);
else serve();
