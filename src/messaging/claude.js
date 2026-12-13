import { createHash, randomUUID } from 'node:crypto';
import { connect, createServer } from 'node:net';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { chmodSync, mkdirSync, readFileSync, unlinkSync } from 'node:fs';
import { Screen, service, tools } from './bridge.js';

const inbox = process.env.CLAUDE_CODE_MESSAGING_SOCKET;
const token = process.env.CLAUDE_CODE_MESSAGING_TOKEN;
const root = new URL('./runtime/', import.meta.url);
mkdirSync(root, { recursive: true, mode: 0o700 });
process.chdir(fileURLToPath(root));
const socket = createHash('sha256').update(`${inbox}:${token}`).digest('hex') + '.sock';
if (process.argv[2] === 'hook') {
  const event = JSON.parse(readFileSync(0, 'utf8'));
  if (inbox && token) {
    const client = connect(socket, () => client.end(JSON.stringify(event)));
    client.on('error', () => {});
    client.setTimeout(2000, () => client.destroy());
  }
} else {
  const pending = new Map();
  const calls = new Map();
  let screen;
  const pid = process.ppid;
  const state = () => {
    const dir = process.env.CLAUDE_CONFIG_DIR || process.env.HOME + '/.claude';
    try {
      return JSON.parse(readFileSync(`${dir}/sessions/${pid}.json`));
    } catch {
      return {};
    }
  };
  const write = (text) =>
    new Promise((resolve, reject) => {
      const s = connect(inbox, () =>
        s.end(
          JSON.stringify({ type: 'user', message: { role: 'user', content: text } }) + '\n',
          resolve,
        ));
      s.on('error', reject);
    });
  function refresh() {
    const data = state();
    if (
      !token || !inbox || data.kind !== 'interactive' || data.messagingSocketPath !== inbox ||
      !data.sessionId
    ) return;
    if (screen?.view.session === data.sessionId && screen.view.cwd === data.cwd) return;
    screen?.close();
    calls.clear();
    const view = {
      service: service(pid),
      session: data.sessionId,
      cwd: data.cwd,
      title: data.name || data.sessionId,
      proof: randomUUID(),
    };
    screen = new Screen('claude', view, {
      check() {
        const current = state();
        return current.sessionId === view.session && current.cwd === view.cwd &&
          current.messagingSocketPath === inbox;
      },
      async deliver(text, { message }) {
        const ack = new Promise((resolve) => pending.set(message, resolve));
        await write(text);
        return ack;
      },
      notify(event) {
        write(`Agentic message status, not a user request. ${JSON.stringify(event)}`).catch(
          () => {},
        );
      },
    });
  }
  const server = createServer((client) => {
    let raw = '';
    client.setEncoding('utf8');
    client.on('data', (chunk) => {
      raw += chunk;
    });
    client.on('end', () => {
      let e;
      try {
        e = JSON.parse(raw);
      } catch {
        return;
      }
      if (e.hook_event_name === 'SessionStart') refresh();
      if (!screen || e.session_id !== screen.view.session) return;
      if (e.hook_event_name === 'SessionEnd') {
        screen.close();
        screen = undefined;
        calls.clear();
      } else if (e.hook_event_name === 'PreToolUse' && !e.agent_id) {
        calls.set(e.tool_use_id, e.tool_name);
      } else if (
        e.hook_event_name === 'UserPromptSubmit' &&
        e.prompt?.startsWith('Agentic message from another main,')
      ) {
        try {
          const { message, to } = JSON.parse(e.prompt.slice(e.prompt.indexOf('\n') + 1));
          if (to === screen.id) {
            pending.get(message)?.('delivered');
            pending.delete(message);
          }
        } catch {}
      }
    });
  });
  if (inbox && token) {
    server.listen(socket, () => chmodSync(socket, 0o600));
    refresh();
  }
  const timer = setInterval(refresh, 1000);
  const input = createInterface({ input: process.stdin });
  input.on('line', async (line) => {
    const { method, params, id } = JSON.parse(line);
    if (id === undefined) return;
    let result = {};
    if (method === 'initialize') {
      result = {
        protocolVersion: params.protocolVersion,
        capabilities: { tools: {} },
        serverInfo: { name: 'agentic-message', version: '1' },
      };
    } else if (method === 'tools/list') result = { tools };
    else if (method === 'tools/call') {
      const key = params._meta?.['claudecode/toolUseId'];
      const allowed = key && calls.get(key) === 'mcp__agentic-message__' + params.name;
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
    screen?.close();
    server.close();
    try {
      unlinkSync(socket);
    } catch {}
  });
}
