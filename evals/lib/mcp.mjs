// A small client for the Prodigy Brain MCP server (solomd-mcp) over stdio.
//
// The eval gives the model the product's REAL tools: the same server an
// outside AI client talks to, with the same checks (a quoted sentence must
// be in its source note, duplicates are refused). So a refusal in an eval
// run is the product refusing, not a re-implementation of it.
import { spawn } from 'node:child_process';

export async function startMcp(exe, args) {
  const child = spawn(exe, args, { stdio: ['pipe', 'pipe', 'pipe'] });
  let buffer = '';
  let nextId = 0;
  const waiting = new Map();
  let failure = null;
  child.on('error', (e) => {
    failure = e;
    for (const { reject } of waiting.values()) reject(e);
    waiting.clear();
  });
  child.stdout.on('data', (chunk) => {
    buffer += chunk;
    let end;
    while ((end = buffer.indexOf('\n')) >= 0) {
      const line = buffer.slice(0, end).trim();
      buffer = buffer.slice(end + 1);
      if (!line) continue;
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue; // not a protocol line
      }
      const entry = msg.id != null ? waiting.get(msg.id) : null;
      if (entry) {
        waiting.delete(msg.id);
        clearTimeout(entry.timer);
        entry.resolve(msg);
      }
    }
  });

  const send = (method, params) =>
    new Promise((resolve, reject) => {
      if (failure) return reject(failure);
      const id = ++nextId;
      const timer = setTimeout(() => {
        waiting.delete(id);
        reject(new Error(`the MCP server did not answer ${method} in 20 s`));
      }, 20_000);
      waiting.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    });

  await send('initialize', {
    protocolVersion: '2025-03-26',
    capabilities: {},
    clientInfo: { name: 'prodigy-brain-evals', version: '1' },
  });
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized', params: {} }) + '\n');

  return {
    /** The tools the server offers, as `{ name, description, inputSchema }`. */
    async listTools() {
      const r = await send('tools/list', {});
      if (r.error) throw new Error(r.error.message);
      return r.result.tools;
    },
    /** Call a tool. Returns `{ ok, text }`: the result text, or the refusal. */
    async call(name, args) {
      const r = await send('tools/call', { name, arguments: args ?? {} });
      if (r.error) return { ok: false, text: r.error.message };
      const text = (r.result.content ?? []).map((c) => c.text ?? '').join('\n');
      return { ok: !r.result.isError, text };
    },
    stop() {
      child.kill();
    },
  };
}
