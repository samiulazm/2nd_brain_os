/**
 * Prodigy Brain — the saved views every vault starts with.
 *
 * The memory layer is plain notes with `type:` in their front matter, and a
 * saved view is a filter over front matter, so the "inboxes" of the product
 * need no new screen: they are four ordinary view files, written once into
 * `.solomd/views/`. The user can edit, reorder or delete them like any view.
 *
 * They are installed once per vault. A marker file beside them records that,
 * so a view the user deleted does not come back, on this device or another.
 */
import type { ViewFile } from './viewFile';

/** Written into `.solomd/views/` once the defaults have been installed. */
export const DEFAULTS_MARKER = '.defaults-installed';

/** Statuses that mean a commitment is no longer open, or is someone else's move. */
const COMMITMENT_NOT_MINE = ['done', 'dropped', 'waiting', 'snoozed'];
/** Statuses that mean an opportunity is over. */
const OPPORTUNITY_OVER = ['acted', 'expired', 'dismissed'];

export const DEFAULT_VIEWS: ViewFile[] = [
  {
    slug: 'open-commitments',
    name: 'Open commitments',
    icon: '◎',
    order: 0,
    columns: ['fm:due', 'fm:person', 'fm:goal'],
    sort: { column: 'fm:due', dir: 'asc' },
    filters: {
      combinator: 'all',
      children: [
        { column: 'fm:type', op: 'equals', value: 'commitment' },
        { column: 'fm:status', op: 'none_of', value: COMMITMENT_NOT_MINE },
      ],
    },
  },
  {
    slug: 'waiting-on',
    name: 'Waiting on others',
    icon: '⧖',
    order: 1,
    columns: ['fm:person', 'fm:due'],
    sort: { column: 'fm:created', dir: 'asc' },
    filters: {
      combinator: 'all',
      children: [
        { column: 'fm:type', op: 'equals', value: 'commitment' },
        { column: 'fm:status', op: 'equals', value: 'waiting' },
      ],
    },
  },
  {
    slug: 'opportunities',
    name: 'Opportunities',
    icon: '✦',
    order: 2,
    columns: ['fm:deadline', 'fm:value', 'fm:effort', 'fm:goal'],
    sort: { column: 'fm:deadline', dir: 'asc' },
    filters: {
      combinator: 'all',
      children: [
        { column: 'fm:type', op: 'equals', value: 'opportunity' },
        { column: 'fm:status', op: 'none_of', value: OPPORTUNITY_OVER },
      ],
    },
  },
  {
    slug: 'goals',
    name: 'Goals',
    icon: '◆',
    order: 3,
    columns: ['fm:status', 'fm:horizon'],
    sort: { column: 'name', dir: 'asc' },
    filters: {
      combinator: 'all',
      children: [{ column: 'fm:type', op: 'equals', value: 'goal' }],
    },
  },
];

/** The default views that are not in the vault yet, by slug. */
export function missingDefaults(existingSlugs: Iterable<string>): ViewFile[] {
  const have = new Set(existingSlugs);
  return DEFAULT_VIEWS.filter((v) => !have.has(v.slug));
}
