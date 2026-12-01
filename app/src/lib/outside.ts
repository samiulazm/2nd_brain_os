/**
 * Prodigy Brain — outside tools (MCP servers the user connected): types and
 * the small decisions of the screen. The rules themselves (nothing offered
 * until ticked, secrets in the keychain) live on the Rust side, in
 * `mcp_client.rs`.
 */

export interface OutsideTool {
  name: string;
  description: string;
  /** The server says the tool only reads. */
  read_only: boolean;
}

export const OUTSIDE_MODES = ['off', 'recipes', 'chat'] as const;
export type OutsideMode = (typeof OUTSIDE_MODES)[number];

/** One connection as `outside_tools_list` returns it. Never a secret value. */
export interface OutsideServer {
  name: string;
  command: string;
  args: string[];
  /** Names of the secret settings the server needs. */
  secrets: string[];
  mode: OutsideMode;
  /** The tools the user ticked. */
  allowed: string[];
  tools: OutsideTool[];
  /** For each name in `secrets`, whether a value is stored. */
  secrets_set: boolean[];
  connected: boolean;
}

/** How much agents used one server (part of the trust report). */
export interface OutsideUse {
  server: string;
  calls: number;
  runs: number;
}

/** A connection name: lower-case letters, digits, `-` and `_`, no `__`. */
export function validServerName(name: string): boolean {
  return /^[a-z0-9_-]{1,24}$/.test(name) && !name.includes('__');
}

/** The name a tool has in a recipe's `tools:` list. */
export function toolId(server: string, tool: string): string {
  return `mcp__${server}__${tool.replace(/[^A-Za-z0-9_-]/g, '_')}`.slice(0, 64);
}

/**
 * Split what the user typed into a program and its arguments. Quotes group
 * words; a backslash is kept as it is, because Windows paths are full of
 * them.
 */
export function splitCommandLine(text: string): string[] {
  const out: string[] = [];
  let current = '';
  let quote: string | null = null;
  let started = false;
  for (const ch of text.trim()) {
    if (quote) {
      if (ch === quote) quote = null;
      else current += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      started = true;
    } else if (/\s/.test(ch)) {
      if (started || current) out.push(current);
      current = '';
      started = false;
    } else {
      current += ch;
    }
  }
  if (started || current) out.push(current);
  return out;
}

/** The command as one line again, for showing. */
export function commandLine(server: Pick<OutsideServer, 'command' | 'args'>): string {
  return [server.command, ...server.args].map((part) => (/\s/.test(part) || part === '' ? `"${part}"` : part)).join(' ');
}

/** `a, B` typed by the user as a list of setting names. */
export function secretNames(text: string): string[] {
  return [...new Set(text.split(/[,\s]+/).map((s) => s.trim()).filter(Boolean))];
}

/** The outside tools one run called, as `server tool ×2`, most used first. */
export function outsideSummary(calls: string[]): string {
  const counts = new Map<string, number>();
  for (const id of calls) {
    const m = /^mcp__(.+?)__(.+)$/.exec(id);
    if (!m) continue;
    const label = `${m[1]} ${m[2]}`;
    counts.set(label, (counts.get(label) ?? 0) + 1);
  }
  return [...counts.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .map(([label, n]) => (n > 1 ? `${label} ×${n}` : label))
    .join(', ');
}
