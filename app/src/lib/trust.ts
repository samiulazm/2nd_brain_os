/**
 * Prodigy Brain — the trust page, the parts with no screen in them.
 *
 * The facts come from `trust_report` on the Rust side (`trust.rs`), which
 * reads the records the app keeps beside each run. What is here only
 * decides how a fact is worded.
 */

import type { OutsideUse } from './outside';

export interface TrustRun {
  run_id: string;
  /** `recipe` (an agent) or `panel` (a chat). */
  kind: string;
  agent: string;
  trigger: string;
  started_at: number;
  seconds: number | null;
  status: string;
  error: string | null;
  provider: string;
  model: string;
  /** The model runs on this computer. */
  local: boolean;
  tokens_in: number;
  tokens_out: number;
  cost_usd: number;
  /** False for a run from before the app wrote down what it sent. */
  sent_recorded: boolean;
  notes_sent: string[];
  secrets_removed: number;
  stopped_by: string | null;
  /** Outside tools the run called (`mcp__server__tool`), one entry per call. */
  outside_calls: string[];
  wrote: string[];
  undone: boolean;
  can_undo: boolean;
}

export interface Totals {
  runs: number;
  notes: number;
  secrets_removed: number;
  cost_usd: number;
  tokens_in: number;
  tokens_out: number;
}

export interface Destination {
  provider: string;
  model: string;
  local: boolean;
  runs: number;
  notes: number;
  cost_usd: number;
}

export interface PrivacySummary {
  exclude: string[];
  in_folders: number;
  marked: string[];
}

export interface TrustReport {
  runs: TrustRun[];
  more: number;
  week: Totals;
  all: Totals;
  destinations: Destination[];
  /** Servers outside the app that agents called. */
  outside: OutsideUse[];
  privacy: PrivacySummary;
}

/** Runs shown before "show older runs". */
export const TRUST_FIRST = 15;

/** How a run ended: which sentence, and the reason that goes in it. */
export function runOutcome(run: TrustRun): { key: string; why: string } {
  if (run.undone) return { key: 'home.trustUndone', why: '' };
  if (run.status === 'running') return { key: 'home.trustRunning', why: '' };
  if (run.stopped_by) return { key: 'home.trustStopped', why: run.stopped_by };
  if (run.status === 'ok') return { key: 'home.trustDone', why: '' };
  return { key: 'home.trustFailed', why: (run.error ?? run.status).replace(/^stopped:\s*/, '') };
}

/** What a run sent out: which sentence. The list of notes follows it. */
export function sentKey(run: TrustRun): string {
  // No tokens in means no request was answered: nothing reached a model.
  if (run.tokens_in === 0 && run.notes_sent.length === 0) return 'home.trustSentNever';
  if (run.local) return 'home.trustSentLocal';
  if (!run.sent_recorded) return 'home.trustSentUnknown';
  if (run.notes_sent.length === 0) return 'home.trustSentNone';
  return 'home.trustSentNotes';
}

/**
 * A folder name as the user typed it, made ready for the list, or `null`
 * when there is nothing to add: blank, already there, or pointing out of
 * the notes folder. Mirrors `Privacy::of` in `brain-core/src/privacy.rs`,
 * which has the last word.
 */
export function folderToAdd(input: string, existing: string[]): string | null {
  const folder = input.trim().replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
  if (!folder) return null;
  if (folder.split('/').some((part) => part === '..' || part === '.' || part === '')) return null;
  if (existing.some((e) => e.toLowerCase() === folder.toLowerCase())) return null;
  return folder;
}

/** `12 s`, `2 min 5 s`. Empty when the run has not ended. */
export function durationText(seconds: number | null): string {
  if (seconds == null) return '';
  if (seconds < 60) return `${seconds} s`;
  const rest = seconds % 60;
  return rest ? `${Math.floor(seconds / 60)} min ${rest} s` : `${Math.floor(seconds / 60)} min`;
}
