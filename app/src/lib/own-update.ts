/**
 * Prodigy Brain's own update check.
 *
 * The update feed of the project this app was forked from is switched off
 * (`UPSTREAM_SERVICES_ENABLED`). This asks one question of one place, when
 * the user clicks, or once a day if they turned on "check for updates
 * automatically" (off by default): what is the newest release in Prodigy
 * Brain's own repository? Nothing about the user or their notes is sent; the
 * request carries nothing but the address.
 */
import { OWN_REPO } from './brand';

export type OwnUpdate =
  | { kind: 'newer'; version: string; url: string }
  | { kind: 'current' }
  /** No release has been published yet. */
  | { kind: 'none' }
  /** GitHub answers only so many unsigned requests per hour from one network. */
  | { kind: 'limited' }
  | { kind: 'failed' };

/** `v5.10.0` as `[5, 10, 0]`. Anything after the numbers (`-beta.1`) is ignored. */
function parts(version: string): number[] {
  const m = /^v?(\d+(?:\.\d+)*)/.exec(version.trim());
  return m ? m[1].split('.').map((n) => Number.parseInt(n, 10)) : [];
}

/** Is `latest` a later version than `current`? */
export function isNewer(latest: string, current: string): boolean {
  const [a, b] = [parts(latest), parts(current)];
  if (a.length === 0 || b.length === 0) return false;
  for (let i = 0; i < Math.max(a.length, b.length); i++) {
    const [x, y] = [a[i] ?? 0, b[i] ?? 0];
    if (x !== y) return x > y;
  }
  return false;
}

const DAY_MS = 24 * 3600 * 1000;

/**
 * Is the daily check due? `last` is the stored time of the last check that
 * got an answer; nothing stored, or a time in the future (the clock was set
 * back), means yes.
 */
export function dueForDailyCheck(last: string | null, now: number): boolean {
  const at = Number(last);
  if (!last || !Number.isFinite(at) || at <= 0 || at > now) return true;
  return now - at >= DAY_MS;
}

/** The page a person opens to get a release. Never an address taken on trust from the reply. */
export function releasesPage(): string {
  return `https://github.com/${OWN_REPO}/releases`;
}

type Get = (url: string, init?: { headers?: Record<string, string>; signal?: AbortSignal }) => Promise<{
  ok: boolean;
  status: number;
  json(): Promise<unknown>;
}>;

/** Ask for the newest release. `get` is `fetch`; a test passes its own. */
export async function checkOwnUpdate(current: string, get: Get = fetch as unknown as Get): Promise<OwnUpdate> {
  try {
    const res = await get(`https://api.github.com/repos/${OWN_REPO}/releases/latest`, {
      headers: { Accept: 'application/vnd.github+json' },
      signal: AbortSignal.timeout(8000),
    });
    if (res.status === 404) return { kind: 'none' };
    if (res.status === 403 || res.status === 429) return { kind: 'limited' };
    if (!res.ok) return { kind: 'failed' };
    const body = (await res.json()) as { tag_name?: unknown; html_url?: unknown };
    const tag = typeof body.tag_name === 'string' ? body.tag_name : '';
    if (parts(tag).length === 0) return { kind: 'failed' };
    if (!isNewer(tag, current)) return { kind: 'current' };
    // Open the release's own page only when it is where it should be.
    const page = typeof body.html_url === 'string' && body.html_url.startsWith(`https://github.com/${OWN_REPO}/releases/`)
      ? body.html_url
      : releasesPage();
    return { kind: 'newer', version: tag.replace(/^v/, ''), url: page };
  } catch {
    return { kind: 'failed' };
  }
}
