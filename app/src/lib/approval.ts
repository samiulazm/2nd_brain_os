/**
 * Prodigy Brain — "may the agent write this?": how a write the model asked
 * for is put to the user in plain words. The waiting itself is on the Rust
 * side (`ai_proxy.rs`, `ask_user`); nothing is written until the user says
 * yes.
 */

/** A write the model asked for, as `solomd://ai-approval-needed` carries it. */
export interface ApprovalRequest {
  request_id: string;
  tool_call_id: string;
  tool: string;
  args: Record<string, unknown>;
  /** For a note tool: the note is already there, so it would be changed. */
  exists?: boolean;
}

/** The longest preview shown. The rest is said to be left out. */
export const PREVIEW_CHARS = 600;

const text = (v: unknown): string => (typeof v === 'string' ? v : v == null ? '' : String(v));

function cut(s: string): string {
  const t = s.trim();
  return t.length > PREVIEW_CHARS ? `${t.slice(0, PREVIEW_CHARS)}…` : t;
}

/**
 * One sentence saying what would happen (a translation key and its
 * parameters), and the text that would be written, if any.
 */
export function describeWrite(req: Pick<ApprovalRequest, 'tool' | 'args' | 'exists'>): {
  key: string;
  params: Record<string, string>;
  preview: string;
} {
  const a = req.args ?? {};
  const path = text(a.path);
  const outside = /^mcp__(.+?)__(.+)$/.exec(req.tool);
  if (outside) {
    return { key: 'agent.askOutside', params: { server: outside[1], tool: outside[2] }, preview: cut(JSON.stringify(a, null, 2)) };
  }
  switch (req.tool) {
    case 'write_note':
      return { key: req.exists ? 'agent.askReplace' : 'agent.askCreate', params: { path }, preview: cut(text(a.content)) };
    case 'append_to_note':
      return { key: 'agent.askAppend', params: { path }, preview: cut(text(a.content)) };
    case 'create_commitment': {
      const extra = [a.person ? `With: ${text(a.person)}` : '', a.due ? `Due: ${text(a.due)}` : '', text(a.source_quote)].filter(Boolean);
      return { key: 'agent.askCommitment', params: { title: text(a.title) }, preview: cut(extra.join('\n')) };
    }
    case 'create_opportunity': {
      const extra = [a.deadline ? `Deadline: ${text(a.deadline)}` : '', text(a.why), text(a.source_quote)].filter(Boolean);
      return { key: 'agent.askOpportunity', params: { title: text(a.title) }, preview: cut(extra.join('\n')) };
    }
    case 'create_capture':
      return { key: 'agent.askCapture', params: {}, preview: cut(text(a.content)) };
    case 'set_memory_status':
      return { key: 'agent.askStatus', params: { path, status: text(a.status) }, preview: '' };
    default:
      return { key: 'agent.askOther', params: { tool: req.tool }, preview: cut(JSON.stringify(a, null, 2)) };
  }
}
