/**
 * Prodigy Brain — Home ("Today"): types and the small decisions of the
 * screen, kept apart from the component so they can be tested.
 *
 * Everything the screen shows comes from the memory tools on the Rust side
 * (`brain_tool`). The facts are decided there; this file only shapes them
 * for display.
 */

/** One item of the brief, as `get_daily_brief` returns it. */
export interface BriefItem {
  slot: string;
  heading: string;
  title: string;
  /** Vault-relative path of the memory note. */
  path: string;
  reason: string;
  next_step: string;
  source?: string;
  inferred: boolean;
}

export interface WelcomeBack {
  days_away: number;
  last_brief: string;
  new_commitments: number;
  passed_their_date: number;
}

export interface Brief {
  date: string;
  day: string;
  items: BriefItem[];
  welcome_back?: WelcomeBack | null;
  open_commitments: number;
  past_their_date: number;
  live_opportunities: number;
  waiting_for_review: number;
  markdown: string;
}

/** One open loop, as `list_open_loops` returns it. */
export interface OpenLoop {
  kind: string;
  title: string;
  path: string;
  status: string;
  due?: string;
  days_until_due?: number;
  overdue: boolean;
  person?: string;
  goal?: string;
}

/** One item of the review queue, as `list_review_queue` returns it. */
export interface ReviewItem {
  path: string;
  status: string;
  title?: string;
  proposed?: string;
  reason?: string;
  source?: string;
  source_quote?: string;
}

/** The answers the user can give about a brief item (brain_feedback). */
export type Feedback = 'done' | 'useful' | 'wrong' | 'later' | 'let_go';

/**
 * The buttons under a brief item, in order. "Useful" is only offered while
 * an item is still inferred: once the user has confirmed it there is nothing
 * left to confirm.
 */
export function feedbackChoices(item: Pick<BriefItem, 'inferred'>): Feedback[] {
  return item.inferred
    ? ['done', 'useful', 'wrong', 'later', 'let_go']
    : ['done', 'later', 'let_go'];
}

/** What agents found and how the user judged it (brain_feedback_summary). */
export interface FeedbackSummary {
  agent_found: number;
  kept: number;
  let_go: number;
  wrong: number;
  not_judged: number;
  precision: number | null;
}

/** Show the summary line only once the user has judged something. */
export function hasVerdicts(s: FeedbackSummary | null): s is FeedbackSummary {
  return !!s && s.kept + s.let_go + s.wrong > 0;
}

/** Home shows this many brief items until the user asks for the rest. */
export const HOME_FIRST = 3;

export function visibleItems<T>(items: T[], showAll: boolean): T[] {
  return showAll ? items : items.slice(0, HOME_FIRST);
}

/** How many items are hidden behind "show all". */
export function hiddenCount(total: number, showAll: boolean): number {
  return showAll ? 0 : Math.max(0, total - HOME_FIRST);
}

/**
 * When something is due, as a translation key and its number. The wording
 * rule of the product applies here too: an item is "past its date", never
 * "overdue".
 */
export function duePhrase(daysUntil: number | null | undefined): { key: string; n: number } {
  if (daysUntil == null || !Number.isFinite(daysUntil)) return { key: 'home.dueNone', n: 0 };
  if (daysUntil < -1) return { key: 'home.duePastMany', n: -daysUntil };
  if (daysUntil === -1) return { key: 'home.duePastOne', n: 1 };
  if (daysUntil === 0) return { key: 'home.dueToday', n: 0 };
  if (daysUntil === 1) return { key: 'home.dueTomorrow', n: 1 };
  return { key: 'home.dueIn', n: daysUntil };
}

/** `brain/commitments/send-deck.md` → `send-deck`. */
export function noteStem(path: string): string {
  const name = path.replace(/\\/g, '/').split('/').pop() ?? path;
  return name.replace(/\.(md|markdown|mdown)$/i, '');
}

/** The same path with forward slashes and no drive-letter case difference. */
export function normPath(path: string): string {
  return path.replace(/\\/g, '/').replace(/^\/\/\?\//, '').toLowerCase();
}

/**
 * The absolute path of a vault-relative note. Prefers the spelling the
 * index already uses for that file, so the tab that opens is the same tab
 * the file tree would open; falls back to joining with the folder.
 */
export function absolutePath(folder: string, rel: string, indexed: readonly string[]): string {
  const want = normPath(`${folder.replace(/[\\/]+$/, '')}/${rel}`);
  const known = indexed.find((p) => normPath(p) === want);
  if (known) return known;
  const sep = folder.includes('\\') && !folder.includes('/') ? '\\' : '/';
  const relNative = sep === '\\' ? rel.replace(/\//g, '\\') : rel;
  return folder.replace(/[\\/]+$/, '') + sep + relNative;
}

/** Whether Home opens by itself when the app starts. On unless switched off. */
export const HOME_ON_LAUNCH_KEY = 'prodigy.home.onLaunch';

export function homeOnLaunch(read: (key: string) => string | null): boolean {
  try {
    return read(HOME_ON_LAUNCH_KEY) !== '0';
  } catch {
    return true;
  }
}

/** Open Home at launch only when it has something to say. */
export function worthOpening(brief: Pick<Brief, 'items' | 'waiting_for_review'> | null): boolean {
  return !!brief && (brief.items.length > 0 || brief.waiting_for_review > 0);
}
