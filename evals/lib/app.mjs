// Talking to a running development build of the app, so an eval can run a
// recipe exactly as the product does: the app's own tool loop, checks, cost
// recording, and whatever model the person chose in AI settings.
//
// This is how a model from a provider other than Anthropic is evaluated.
// The key never leaves the app: this client only asks the app to run a
// recipe and then reads what the app wrote.
//
// It needs a debug build (`pnpm tauri dev`): only that build starts the
// local bridge this talks to, and only on 127.0.0.1 with a token the app
// writes to its own data folder.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const APP_ID = 'app.prodigybrain';

export function appDataDir() {
  if (process.env.PRODIGY_APP_DATA) return process.env.PRODIGY_APP_DATA;
  if (process.platform === 'win32') return path.join(process.env.APPDATA ?? path.join(os.homedir(), 'AppData', 'Roaming'), APP_ID);
  if (process.platform === 'darwin') return path.join(os.homedir(), 'Library', 'Application Support', APP_ID);
  return path.join(process.env.XDG_CONFIG_HOME ?? path.join(os.homedir(), '.config'), APP_ID);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** Connect to the running development app. Throws a plain message if it is not there. */
export async function connectApp() {
  const dir = appDataDir();
  let port;
  let token;
  try {
    port = fs.readFileSync(path.join(dir, 'dev-bridge.port'), 'utf8').trim();
    token = fs.readFileSync(path.join(dir, 'dev-bridge.token'), 'utf8').trim();
  } catch {
    throw new Error(`no development app found (nothing in ${dir}). Start one with "pnpm tauri dev" in app/ and try again.`);
  }

  async function evalJs(script) {
    let response;
    try {
      response = await fetch(`http://127.0.0.1:${port}/eval`, {
        method: 'POST',
        headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' },
        body: JSON.stringify({ script }),
      });
    } catch {
      throw new Error('the development app is not running (its bridge did not answer). Start it with "pnpm tauri dev" in app/.');
    }
    const body = await response.json();
    if (!body.ok) throw new Error(`the app could not run the request: ${body.error}`);
    return body.value;
  }

  /** Call one of the app's commands. Throws the app's own error text. */
  async function invoke(cmd, args = {}) {
    const out = await evalJs(
      `return (async () => { try { return { value: await window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args)}) }; } catch (e) { return { error: String(e) }; } })()`,
    );
    if (out && out.error) throw new Error(out.error);
    return out?.value;
  }

  /**
   * Run a recipe now and wait for it to finish, however long the model
   * takes. Returns the run's record from the app's history.
   */
  async function runRecipe(workspace, slug, { timeoutMs = 10 * 60_000, onTick } = {}) {
    const slot = `__evalRun_${Date.now()}`;
    await evalJs(
      `window[${JSON.stringify(slot)}] = { done: false };
       window.__TAURI_INTERNALS__.invoke('recipes_run_now', ${JSON.stringify({ workspace, slug })}).then(
         (id) => { window[${JSON.stringify(slot)}] = { done: true, id }; },
         (e) => { window[${JSON.stringify(slot)}] = { done: true, error: String(e) }; });
       return true;`,
    );
    const started = Date.now();
    for (;;) {
      await sleep(3000);
      const state = await evalJs(`return window[${JSON.stringify(slot)}] ?? null`);
      if (state?.done) {
        if (state.error) throw new Error(state.error);
        const history = await invoke('recipes_history', { workspace });
        return (Array.isArray(history) ? history : []).find((r) => r.run_id === state.id) ?? { run_id: state.id };
      }
      if (Date.now() - started > timeoutMs) throw new Error(`the run did not finish in ${Math.round(timeoutMs / 60_000)} minutes`);
      onTick?.(Math.round((Date.now() - started) / 1000));
    }
  }

  /** The provider and model recipes run on: what AI settings name. */
  function defaultAi() {
    try {
      return JSON.parse(fs.readFileSync(path.join(dir, 'recipe-default-ai.json'), 'utf8'));
    } catch {
      return null;
    }
  }

  return { evalJs, invoke, runRecipe, defaultAi };
}

/** What a finished run did, read from the trace the app keeps beside it. */
export function readTrace(workspace, runId) {
  const file = path.join(workspace, '.solomd', 'agent-runs', runId, 'trace.jsonl');
  const out = { model_calls: 0, tool_calls: {}, refusals: [], outside_list: 0 };
  if (!fs.existsSync(file)) return out;
  for (const line of fs.readFileSync(file, 'utf8').split('\n')) {
    if (!line.trim()) continue;
    let step;
    try {
      step = JSON.parse(line);
    } catch {
      continue;
    }
    if (step.kind === 'model_call') out.model_calls += 1;
    if (step.kind === 'tool_call') {
      const name = step.name ?? step.tool ?? '?';
      out.tool_calls[name] = (out.tool_calls[name] ?? 0) + 1;
    }
    if (step.kind === 'tool_result') {
      const text = typeof step.result === 'string' ? step.result : JSON.stringify(step.result ?? step.content ?? step.error ?? '');
      if (/is not available in this run/.test(text)) out.outside_list += 1;
      const refusal = /(not found in [^"\\]{0,80}|already recorded[^"\\]{0,80}|must be YYYY-MM-DD[^"\\]{0,40}|write-cap[^"\\]{0,60}|must be between[^"\\]{0,40})/.exec(text);
      if (refusal) out.refusals.push(refusal[1]);
    }
  }
  return out;
}
