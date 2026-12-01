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
  /** Today's and tomorrow's calendar, when one is connected. */
  calendar?: BriefEvent[];
  /** Entries left out because a day had too many. */
  calendar_more?: number;
}

/** One calendar entry in the brief. */
export interface BriefEvent {
  when: 'Today' | 'Tomorrow';
  /** `09:00 to 09:30`, `14:00` or `All day`. */
  time: string;
  title: string;
  location?: string;
}

/** The brief's calendar entries by day, in the order they are shown. */
export function calendarDays(events: BriefEvent[] | undefined): { when: BriefEvent['when']; events: BriefEvent[] }[] {
  return (['Today', 'Tomorrow'] as const)
    .map((when) => ({ when, events: (events ?? []).filter((e) => e.when === when) }))
    .filter((d) => d.events.length > 0);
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

// ---------------------------------------------------------------------------
// The vault scan
// ---------------------------------------------------------------------------

/** What a scan would cover and roughly cost (`scan_plan`). */
export interface ScanPlan {
  has_recipe: boolean;
  not_yet: number;
  runs: number;
  already_done: number;
  too_large: number;
  est_tokens_in: number;
  est_tokens_out: number;
  est_cost_usd: number;
  provider: string;
  model: string;
  key_missing: boolean;
}

/** Where a scan stands (`scan_status`, and the `solomd://scan-progress` event). */
export interface ScanStatus {
  state: 'idle' | 'starting' | 'running' | 'done' | 'stopped' | string;
  total: number;
  done: number;
  failed: number;
  filed: number;
  current?: string | null;
  waiting?: string | null;
}

/** The bundled recipes a vault needs for the loop to turn. */
export const STARTER_RECIPES = ['12-commitment-catcher', '14-daily-brief'] as const;

/**
 * The agents that came after the first two: the opportunity radar (once a
 * day), follow-up drafts (weekday mornings) and the weekly review (Sunday).
 * Setup turns them on with the starter pair; a folder set up before they
 * existed is offered them once.
 */
export const MORE_RECIPES = ['13-opportunity-radar', '16-follow-up-drafts', '15-brain-weekly-review'] as const;

/** Every agent "Turn it on" installs, in the order they are installed. */
export const ALL_AGENT_RECIPES = [...STARTER_RECIPES, ...MORE_RECIPES] as const;

/** A bundled recipe's name once installed: '12-commitment-catcher' becomes 'commitment-catcher'. */
export function recipeSlug(stem: string): string {
  return stem.replace(/^\d+-/, '');
}

/**
 * The newer agents a folder does not have yet. Empty while the starter
 * pair is missing too: then setup is the place, not an extra offer.
 */
export function missingAgents(installed: Iterable<string>): string[] {
  const have = new Set(installed);
  if (!STARTER_RECIPES.every((stem) => have.has(recipeSlug(stem)))) return [];
  return MORE_RECIPES.filter((stem) => !have.has(recipeSlug(stem))).map(recipeSlug);
}

/** Where "not now" for the offer of newer agents is remembered, per folder. */
export function agentsOfferKey(folder: string): string {
  return `prodigy.agents.offer:${normPath(folder).replace(/\/+$/, '')}`;
}

/**
 * The sizes offered for a scan: 10, 30 and 100, as far as there are that
 * many notes, and never more choices than make a difference. With 45 notes
 * waiting the choices are 10, 30 and 45.
 */
export function scanSizes(notYet: number): number[] {
  if (notYet <= 0) return [];
  const sizes = [10, 30, 100].filter((n) => n < notYet);
  sizes.push(Math.min(notYet, 500));
  return sizes;
}

/** The size picked when the user has not chosen: small, so a first try is cheap. */
export function defaultScanSize(notYet: number): number {
  return scanSizes(notYet)[0] ?? 0;
}

export function scanActive(status: ScanStatus | null): boolean {
  return !!status && (status.state === 'starting' || status.state === 'running');
}

/** `46313` → `46k`; `1250000` → `1.3M`. */
export function tokensText(n: number): string {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${Math.round(n / 1_000)}k`;
  return String(Math.max(0, Math.round(n)));
}

/**
 * A cost estimate as text, or '' when the model's price is not known. It is
 * an estimate, so it is rounded like one: two digits that mean something.
 */
export function costText(usd: number): string {
  if (!Number.isFinite(usd) || usd <= 0) return '';
  if (usd < 0.01) return 'under $0.01';
  if (usd < 1) return `$${usd.toFixed(2)}`;
  if (usd < 10) return `$${usd.toFixed(1)}`;
  return `$${Math.round(usd)}`;
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

/** A goal that looks like it is drifting, with the question to ask (`brain_goal_questions`). */
export interface GoalQuestion {
  title: string;
  path: string;
  open: number;
  quiet_days: number | null;
  postponed: number;
  question?: string;
}

/** The answers a goal question takes, in the order they are shown. */
export const GOAL_ANSWERS = ['keep', 'pause', 'let_go'] as const;
export type GoalAnswer = (typeof GOAL_ANSWERS)[number];

/** What the setup panel knows about a folder. */
export interface SetupState {
  /** How many goal notes the folder has. */
  goals: number;
  /** A model key is stored for the chosen provider (or the provider needs none). */
  modelConnected: boolean;
  /** The commitment catcher and the daily brief are installed in the folder. */
  agentsOn: boolean;
  /** Start at login; null where the platform has no such thing. */
  startAtLogin: boolean | null;
}

/** The three steps that must be done; start at login is only an offer. */
export function setupComplete(s: SetupState | null): boolean {
  return !!s && s.goals > 0 && s.modelConnected && s.agentsOn;
}

/** How many of the three required steps are still open. */
export function setupOpenSteps(s: SetupState): number {
  return [s.goals > 0, s.modelConnected, s.agentsOn].filter((done) => !done).length;
}

/**
 * The goals a user typed, ready to save: trimmed, without empty lines, the
 * same goal only once whatever its capitals, and at most three.
 */
export function cleanGoals(inputs: readonly string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of inputs) {
    const title = raw.replace(/\s+/g, ' ').trim();
    const key = title.toLowerCase();
    if (!title || seen.has(key)) continue;
    seen.add(key);
    out.push(title);
    if (out.length === 3) break;
  }
  return out;
}

/** Remembered per folder: the setup panel was finished or hidden there. */
export function setupSeenKey(folder: string): string {
  return `prodigy.setup.seen:${normPath(folder).replace(/\/+$/, '')}`;
}

export function setupSeen(folder: string, read: (key: string) => string | null): boolean {
  try {
    return read(setupSeenKey(folder)) === '1';
  } catch {
    return false;
  }
}

export function markSetupSeen(folder: string, write: (key: string, value: string) => void): void {
  try {
    write(setupSeenKey(folder), '1');
  } catch {
    /* storage blocked: the panel shows again next time, which is harmless */
  }
}

/**
 * Open Home at launch? When it has something to say, and also for a folder
 * that has not been set up yet: a new user must land on the setup panel,
 * not on an empty editor.
 */
export function openHomeAtLaunch(
  brief: Pick<Brief, 'items' | 'waiting_for_review'> | null,
  folder: string,
  read: (key: string) => string | null,
): boolean {
  if (!homeOnLaunch(read)) return false;
  return worthOpening(brief) || !setupSeen(folder, read);
}

/** A draft for something another person owes the user (brain_follow_ups). */
export interface FollowUp {
  title: string;
  /** Vault-relative path of the commitment note. */
  path: string;
  person?: string;
  days_waiting: number;
  reason: string;
  /** The message. The app never sends it. */
  draft: string;
  /** True when a model worded it, false for the plain draft. */
  worded: boolean;
  times_sent: number;
}

/**
 * What the user can say about a draft, in the order shown: they sent it
 * themselves, the other person has done the thing, or not now.
 */
export const FOLLOW_UP_ANSWERS = ['sent', 'done', 'later'] as const;
export type FollowUpAnswer = (typeof FOLLOW_UP_ANSWERS)[number];

/** One person on record (brain_people). */
export interface PersonSummary {
  name: string;
  path?: string;
  you_owe: number;
  they_owe: number;
  past_date: number;
}

export interface PersonLine {
  title: string;
  path: string;
  note: string;
}

/** Everything on record about one person (brain_person_brief). */
export interface PersonBrief {
  name: string;
  path?: string;
  about: string;
  you_owe: PersonLine[];
  they_owe: PersonLine[];
  closed: PersonLine[];
  last_mentioned?: { path: string; day: string; days_ago: number };
  mentioned_in: { path: string; day: string; days_ago: number }[];
  mentions: number;
}

/** Home lists at most this many people. */
export const HOME_PEOPLE = 6;

/** The people Home lists: those with something open, in the order given. */
export function peopleOnHome(people: PersonSummary[]): PersonSummary[] {
  return people.filter((p) => p.you_owe + p.they_owe > 0).slice(0, HOME_PEOPLE);
}

/** What is open with a person, as translation keys and their numbers. */
export function personCounts(p: PersonSummary): { key: string; n: number }[] {
  const out: { key: string; n: number }[] = [];
  if (p.you_owe > 0) out.push({ key: 'home.peopleYouOwe', n: p.you_owe });
  if (p.they_owe > 0) out.push({ key: 'home.peopleTheyOwe', n: p.they_owe });
  if (p.past_date > 0) out.push({ key: 'home.peoplePast', n: p.past_date });
  return out;
}

/** What an import of saved mail did (brain_import_mail, brain_mail_sweep). */
export interface MailImport {
  added: string[];
  already_there: number;
  unreadable: number;
  left_out: number;
}

/** What to tell the user after an import, as a translation key and its numbers. */
export function mailImportMessage(m: MailImport): { key: string; n: number; kind: 'success' | 'info' } {
  if (m.added.length > 0) return { key: 'home.mailAdded', n: m.added.length, kind: 'success' };
  if (m.already_there > 0) return { key: 'home.mailAlready', n: m.already_there, kind: 'info' };
  return { key: 'home.mailNothing', n: m.unreadable, kind: 'info' };
}

/** Phone capture as the app reports it (phone_capture_state). */
export interface PhoneCapture {
  enabled: boolean;
  running: boolean;
  /** The link to open on the phone; absent while off or with no local network. */
  url?: string;
  local_only: boolean;
  error?: string;
}

/** The one line under the phone button, as a translation key. */
export function phoneLine(p: PhoneCapture | null): string {
  if (!p || !p.enabled) return 'home.phoneHintOff';
  if (p.error) return 'home.phoneHintError';
  return p.url ? 'home.phoneHintOn' : 'home.phoneNoNetwork';
}

/** One calendar event, as the app holds it. */
export interface CalendarEvent {
  day: number;
  start?: number;
  end?: number;
  title: string;
  location?: string;
}

/** Whether a calendar is connected (calendar_status). Never the address. */
export interface CalendarStatus {
  connected: boolean;
  host?: string;
  fetched_at?: number;
  error?: string;
  today: CalendarEvent[];
  tomorrow: CalendarEvent[];
}

/**
 * Can this be an address of a calendar feed? A quick check before the app
 * is asked; the app checks again and reads the feed before keeping it.
 */
export function looksLikeFeedAddress(text: string): boolean {
  const a = text.trim();
  if (!a || /\s/.test(a)) return false;
  return /^(https|webcals?):\/\/[^/]+\/.+/i.test(a) || /^http:\/\/(localhost|127\.0\.0\.1)(:\d+)?\/.+/i.test(a);
}
