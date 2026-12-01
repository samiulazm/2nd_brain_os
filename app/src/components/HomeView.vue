<script setup lang="ts">
/**
 * Prodigy Brain — Home ("Today").
 *
 * Center-pane overlay (same App.vue swap convention as InboxView): replaces
 * the editor while `homeOpen` is true. Opened from the sidebar, by the
 * `solomd:open-home` event, and by itself at launch when there is something
 * to say (see lib/home.ts `worthOpening`).
 *
 * Four parts, top to bottom:
 *   1. today's brief — the first three items, the rest one click away;
 *   2. a capture box that saves to the inbox;
 *   3. "What am I forgetting?" — every open commitment, soonest first;
 *   4. the review queue — what an agent proposed and a check refused, with
 *      Accept and Dismiss.
 *
 * No model is involved in anything shown here. The facts come from the
 * memory tools on the Rust side through `brain_tool`; this component only
 * lays them out. Accept / Dismiss go through `brain_review_resolve`, which
 * is deliberately a command for this screen and not an agent tool.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useWorkspaceStore } from '../stores/workspace';
import { useWorkspaceIndexStore } from '../stores/workspaceIndex';
import { useToastsStore } from '../stores/toasts';
import { useFiles } from '../composables/useFiles';
import { useHomeView } from '../composables/useHomeView';
import { useTrustView } from '../composables/useTrustView';
import { useI18n } from '../i18n';
import HomeSetup from './HomeSetup.vue';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { QR_MAX_BYTES, qrMatrix, qrSvgPath } from '../lib/qr';
import {
  HOME_ON_LAUNCH_KEY,
  ALL_AGENT_RECIPES,
  agentsOfferKey,
  missingAgents,
  recipeSlug,
  absolutePath,
  costText,
  defaultScanSize,
  duePhrase,
  feedbackChoices,
  GOAL_ANSWERS,
  type GoalAnswer,
  type GoalQuestion,
  FOLLOW_UP_ANSWERS,
  calendarDays,
  looksLikeFeedAddress,
  mailImportMessage,
  type MailImport,
  phoneLine,
  type PhoneCapture,
  peopleOnHome,
  personCounts,
  type CalendarStatus,
  type FollowUp,
  type FollowUpAnswer,
  type PersonBrief,
  type PersonSummary,
  scanActive,
  scanSizes,
  setupSeen,
  tokensText,
  type ScanPlan,
  type ScanStatus,
  hasVerdicts,
  hiddenCount,
  homeOnLaunch,
  visibleItems,
  type Brief,
  type BriefItem,
  type Feedback,
  type FeedbackSummary,
  type OpenLoop,
  type ReviewItem,
} from '../lib/home';

const { t } = useI18n();
const workspace = useWorkspaceStore();
const index = useWorkspaceIndexStore();
const toasts = useToastsStore();
const files = useFiles();
const home = useHomeView();
const { openTrust } = useTrustView();

const folder = computed(() => workspace.currentFolder);

const brief = ref<Brief | null>(null);
const review = ref<ReviewItem[]>([]);
const loops = ref<OpenLoop[] | null>(null);
const loading = ref(false);
const failed = ref('');
const showAll = ref(false);
const captureText = ref('');
const capturing = ref(false);
const resolving = ref('');
const summary = ref<FeedbackSummary | null>(null);
// Goals that look like they are drifting, each with a question.
const goalQuestions = ref<GoalQuestion[]>([]);
const answering = ref('');
// Drafts for what other people owe the user. Never sent by the app.
const followUps = ref<FollowUp[]>([]);
// People with something open, and the brief of the one that is opened.
const people = ref<PersonSummary[]>([]);
const openPerson = ref('');
const personBrief = ref<PersonBrief | null>(null);
// The calendar: whether one is connected, and the form to connect one.
const calendar = ref<CalendarStatus | null>(null);
const calendarForm = ref(false);
const calendarAddress = ref('');
const calendarBusy = ref(false);
const calendarError = ref('');
const importingMail = ref(false);
// The user's own rating of today's brief, 1 to 5. Counted on the trust page.
const briefRating = ref<number | null>(null);
async function rateBrief(n: number) {
  if (!folder.value) return;
  try {
    briefRating.value = await invoke<number>('brain_rate_brief', { workspace: folder.value, rating: n });
  } catch (e) {
    toasts.error(String(e));
  }
}
// Agents added after this folder was set up, offered once.
const newAgents = ref<string[]>([]);
// Capture from the phone: a page this computer serves on the home Wi-Fi.
const phone = ref<PhoneCapture | null>(null);
const phonePanel = ref(false);
const phoneBusy = ref(false);
const phoneCode = computed(() => {
  const url = phone.value?.url;
  if (!url || new TextEncoder().encode(url).length > QR_MAX_BYTES) return null;
  try {
    return qrSvgPath(qrMatrix(url));
  } catch {
    return null;
  }
});
// The vault scan.
const scanPlan = ref<ScanPlan | null>(null);
const scanSize = ref(0);
const scan = ref<ScanStatus | null>(null);
const scanBusy = ref(false);
// The setup panel: shown until this folder was set up, or the user hid it.
const setupHidden = ref(false);
const showSetup = computed(
  () => !!folder.value && !setupHidden.value && !setupSeen(folder.value, (k) => localStorage.getItem(k)),
);
const onLaunch = ref(homeOnLaunch((k) => localStorage.getItem(k)));
// Set when the folder refuses writes (see `brain_folder_writable`).
const writeBlocked = ref<{ ok: boolean; reason: string; detail: string } | null>(null);
const onWindows = typeof navigator !== 'undefined' && /Windows/i.test(navigator.userAgent);

/** Can anything be saved in this folder? True when it can, or when unknown. */
async function checkWrite(): Promise<boolean> {
  if (!folder.value) {
    writeBlocked.value = null;
    return true;
  }
  try {
    const w = await invoke<{ ok: boolean; reason: string; detail: string }>('brain_folder_writable', {
      workspace: folder.value,
    });
    writeBlocked.value = w.ok || w.reason !== 'blocked' ? null : w;
    return w.ok;
  } catch {
    writeBlocked.value = null; // a build without the check
    return true;
  }
}

async function brain<T>(tool: string, args: Record<string, unknown> = {}): Promise<T> {
  return invoke<T>('brain_tool', { workspace: folder.value, tool, args });
}

async function refresh() {
  if (!folder.value) {
    brief.value = null;
    review.value = [];
    loops.value = null;
    return;
  }
  loading.value = true;
  try {
    // Saved messages lying in the inbox folder become notes first, so the
    // brief below already counts them.
    const swept = await invoke<MailImport>('brain_mail_sweep', { workspace: folder.value }).catch(() => null);
    if (swept && swept.added.length > 0) toasts.success(t('home.mailAdded', { n: swept.added.length }));
    const [b, r, s] = await Promise.all([
      brain<Brief>('get_daily_brief'),
      brain<{ review: ReviewItem[] }>('list_review_queue'),
      invoke<FeedbackSummary>('brain_feedback_summary', { workspace: folder.value }).catch(() => null),
    ]);
    brief.value = b;
    review.value = r.review ?? [];
    summary.value = s;
    goalQuestions.value = await invoke<GoalQuestion[]>('brain_goal_questions', { workspace: folder.value }).catch(
      () => [],
    );
    const [f, p, c] = await Promise.all([
      invoke<FollowUp[]>('brain_follow_ups', { workspace: folder.value }).catch(() => []),
      invoke<PersonSummary[]>('brain_people', { workspace: folder.value }).catch(() => []),
      invoke<CalendarStatus>('calendar_status').catch(() => null),
    ]);
    followUps.value = f;
    people.value = peopleOnHome(p);
    calendar.value = c;
    phone.value = await invoke<PhoneCapture>('phone_capture_state').catch(() => null);
    briefRating.value = await invoke<number | null>('brain_brief_rating', { workspace: folder.value }).catch(() => null);
    await loadNewAgents();
    if (openPerson.value && !people.value.some((x) => x.name === openPerson.value)) {
      openPerson.value = '';
      personBrief.value = null;
    }
    if (!scanActive(scan.value)) void loadScanPlan();
    if (loops.value) await loadLoops();
    failed.value = '';
  } catch (e) {
    failed.value = String(e);
  } finally {
    loading.value = false;
  }
}

/** What a scan of `scanSize` notes would cover and cost. Sends nothing. */
async function loadScanPlan() {
  if (!folder.value) {
    scanPlan.value = null;
    return;
  }
  try {
    // First ask with no limit worth mentioning, to learn how many notes wait.
    if (!scanSize.value) {
      const all = await invoke<ScanPlan>('scan_plan', { workspace: folder.value, limit: 1 });
      scanSize.value = defaultScanSize(all.not_yet);
      if (!all.has_recipe || !all.not_yet) {
        scanPlan.value = all;
        return;
      }
    }
    scanPlan.value = await invoke<ScanPlan>('scan_plan', { workspace: folder.value, limit: scanSize.value });
  } catch {
    scanPlan.value = null; // a build without the scan
  }
}

function pickScanSize(n: number) {
  scanSize.value = n;
  void loadScanPlan();
}

async function startScan() {
  if (!folder.value || scanBusy.value || !scanSize.value) return;
  scanBusy.value = true;
  try {
    scan.value = await invoke<ScanStatus>('scan_start', { workspace: folder.value, limit: scanSize.value });
  } catch (e) {
    toasts.error(String(e));
  } finally {
    scanBusy.value = false;
  }
}

async function stopScan() {
  try {
    scan.value = await invoke<ScanStatus>('scan_stop');
  } catch (e) {
    toasts.error(String(e));
  }
}

/** Put the commitment catcher and the daily brief into this folder. */
/** Which of the newer agents this folder lacks, unless the user said "not now". */
async function loadNewAgents() {
  if (!folder.value) {
    newAgents.value = [];
    return;
  }
  let declined = false;
  try {
    declined = localStorage.getItem(agentsOfferKey(folder.value)) === '1';
  } catch {
    /* no storage: offer */
  }
  const have = declined
    ? []
    : await invoke<{ slug: string }[]>('recipes_list', { workspace: folder.value }).catch(() => []);
  newAgents.value = declined ? [] : missingAgents(have.map((r) => r.slug));
}

function declineNewAgents() {
  if (!folder.value) return;
  try {
    localStorage.setItem(agentsOfferKey(folder.value), '1');
  } catch {
    /* no storage */
  }
  newAgents.value = [];
}

async function turnOnAgents() {
  if (!folder.value || scanBusy.value) return;
  scanBusy.value = true;
  try {
    const have = await invoke<{ slug: string }[]>('recipes_list', { workspace: folder.value });
    const slugs = new Set(have.map((r) => r.slug));
    for (const stem of ALL_AGENT_RECIPES) {
      if (!slugs.has(recipeSlug(stem))) {
        await invoke('cookbook_install', { workspace: folder.value, fileStem: stem });
      }
    }
    await invoke('recipes_list', { workspace: folder.value });
    newAgents.value = [];
    toasts.success(t('home.scanTurnedOn'));
    scanSize.value = 0;
    await loadScanPlan();
  } catch (e) {
    // A folder that refuses writes gets the notice at the top, in plain
    // words, in place of the system's own error.
    if (await checkWrite()) toasts.error(String(e));
  } finally {
    scanBusy.value = false;
  }
}

function onScanProgress(status: ScanStatus) {
  const wasActive = scanActive(scan.value);
  scan.value = status;
  if (wasActive && !scanActive(status)) {
    // Finished or stopped: what is left to scan has changed.
    scanSize.value = 0;
    void loadScanPlan();
    scheduleRefresh();
    // Show what it found. The brief has room for one promise; the rest
    // would otherwise sit behind a button.
    if (status.filed > 0) void loadLoops().catch(() => {});
  }
}

async function loadLoops() {
  const out = await brain<{ open_loops: OpenLoop[] }>('list_open_loops');
  loops.value = out.open_loops ?? [];
}

async function toggleLoops() {
  if (loops.value) {
    loops.value = null;
    return;
  }
  try {
    await loadLoops();
  } catch (e) {
    toasts.error(String(e));
  }
}

const shownItems = computed(() => visibleItems(brief.value?.items ?? [], showAll.value));
const moreCount = computed(() => hiddenCount(brief.value?.items.length ?? 0, showAll.value));

function openNote(rel: string) {
  if (!folder.value) return;
  const path = absolutePath(folder.value, rel, index.entries.map((e) => e.path));
  void files.openPath(path, { bypassNewWindow: true });
}

async function saveCapture() {
  const content = captureText.value.trim();
  if (!content || capturing.value) return;
  capturing.value = true;
  try {
    await brain('create_capture', { content, source: 'home' });
    captureText.value = '';
    toasts.success(t('home.captureSaved'));
  } catch (e) {
    toasts.error(String(e));
  } finally {
    capturing.value = false;
  }
}

async function resolve(item: ReviewItem, decision: 'accept' | 'dismiss') {
  if (!folder.value || resolving.value) return;
  resolving.value = item.path;
  try {
    await invoke('brain_review_resolve', { workspace: folder.value, path: item.path, decision });
    toasts.success(decision === 'accept' ? t('home.reviewAccepted') : t('home.reviewDismissed'));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    resolving.value = '';
  }
}

/** The user's answer about a brief item: written into the note, then the
 *  brief is put together again so the next thing can move up. */
async function answer(item: BriefItem, feedback: Feedback) {
  if (!folder.value || answering.value) return;
  answering.value = item.path;
  try {
    await invoke('brain_feedback', { workspace: folder.value, path: item.path, feedback });
    toasts.success(t('home.fbDone_' + feedback));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    answering.value = '';
  }
}

/** The user's answer about a goal. Nothing else ever changes a goal. */
async function answerGoal(goal: GoalQuestion, choice: GoalAnswer) {
  if (!folder.value || answering.value) return;
  answering.value = goal.path;
  try {
    await invoke('brain_goal_answer', { workspace: folder.value, path: goal.path, answer: choice });
    toasts.success(t('home.goalQDone_' + choice));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    answering.value = '';
  }
}

/** Pick saved emails or a mailbox export; each message becomes a note in the inbox. */
async function addMail() {
  if (!folder.value || importingMail.value) return;
  let picked: string | string[] | null = null;
  try {
    picked = await openDialog({
      multiple: true,
      title: t('home.mailPick'),
      filters: [{ name: t('home.mailFilter'), extensions: ['eml', 'mbox', 'mbx'] }],
    });
  } catch (e) {
    toasts.error(String(e));
    return;
  }
  const paths = Array.isArray(picked) ? picked : picked ? [picked] : [];
  if (paths.length === 0) return;
  importingMail.value = true;
  try {
    const out = await invoke<MailImport>('brain_import_mail', { workspace: folder.value, paths });
    const msg = mailImportMessage(out);
    const text = t(msg.key, { n: msg.n });
    if (msg.kind === 'success') toasts.success(text);
    else toasts.info(text);
    if (out.added.length > 0) await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    importingMail.value = false;
  }
}

async function phoneCommand(command: string, args: Record<string, unknown>, done: string) {
  if (phoneBusy.value) return;
  phoneBusy.value = true;
  try {
    phone.value = await invoke<PhoneCapture>(command, args);
    if (phone.value?.error) toasts.error(t('home.phoneError', { error: phone.value.error }));
    else toasts.success(t(done));
  } catch (e) {
    toasts.error(String(e));
  } finally {
    phoneBusy.value = false;
  }
}
const phoneOn = () => phoneCommand('phone_capture_set_enabled', { enabled: true }, 'home.phoneOnToast');
const phoneOff = () => phoneCommand('phone_capture_set_enabled', { enabled: false }, 'home.phoneOffToast');
const phoneNewLink = () => phoneCommand('phone_capture_new_link', {}, 'home.phoneNewToast');
async function copyPhoneLink() {
  if (!phone.value?.url) return;
  try {
    await navigator.clipboard.writeText(phone.value.url);
    toasts.success(t('home.phoneCopied'));
  } catch (e) {
    toasts.error(String(e));
  }
}

/** Copy a draft so the user can paste it where they write to people. */
async function copyDraft(item: FollowUp) {
  try {
    await navigator.clipboard.writeText(item.draft);
    toasts.success(t('home.followCopied'));
  } catch (e) {
    toasts.error(String(e));
  }
}

/**
 * What the user says about a draft. "sent" and "later" rest the item for a
 * week; "done" closes the commitment. None of them sends anything.
 */
async function answerFollowUp(item: FollowUp, choice: FollowUpAnswer) {
  if (!folder.value || answering.value) return;
  answering.value = item.path;
  try {
    if (choice === 'done') {
      await invoke('brain_feedback', { workspace: folder.value, path: item.path, feedback: 'done' });
    } else {
      await invoke('brain_follow_up_mark', { workspace: folder.value, path: item.path, action: choice });
    }
    toasts.success(t('home.followDone_' + choice));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    answering.value = '';
  }
}

/** Open or close what is on record about a person. */
async function togglePerson(person: PersonSummary) {
  if (!folder.value) return;
  if (openPerson.value === person.name) {
    openPerson.value = '';
    personBrief.value = null;
    return;
  }
  try {
    personBrief.value = await invoke<PersonBrief>('brain_person_brief', { workspace: folder.value, name: person.name });
    openPerson.value = person.name;
  } catch (e) {
    toasts.error(String(e));
  }
}

function personMeta(person: PersonSummary): string {
  return personCounts(person)
    .map((c) => t(c.key, { n: c.n }))
    .join(' · ');
}

/** Connect a calendar. The app reads the feed once before it keeps the address. */
async function connectCalendar() {
  if (calendarBusy.value) return;
  if (!looksLikeFeedAddress(calendarAddress.value)) {
    calendarError.value = t('home.calBadAddress');
    return;
  }
  calendarBusy.value = true;
  calendarError.value = '';
  try {
    calendar.value = await invoke<CalendarStatus>('calendar_set_feed', { address: calendarAddress.value });
    calendarAddress.value = '';
    calendarForm.value = false;
    toasts.success(t('home.calConnected'));
    await refresh();
  } catch (e) {
    calendarError.value = String(e);
  } finally {
    calendarBusy.value = false;
  }
}

async function disconnectCalendar() {
  if (calendarBusy.value) return;
  calendarBusy.value = true;
  try {
    calendar.value = await invoke<CalendarStatus>('calendar_remove');
    toasts.success(t('home.calRemoved'));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    calendarBusy.value = false;
  }
}

function due(loop: OpenLoop): string {
  const phrase = duePhrase(loop.days_until_due);
  return t(phrase.key, { n: phrase.n });
}

watch(onLaunch, (v) => {
  try {
    localStorage.setItem(HOME_ON_LAUNCH_KEY, v ? '1' : '0');
  } catch {
    /* storage blocked: the default (on) stays */
  }
});

// A note changed somewhere (a capture, a run, an edit): show the new state,
// but not once per file of a burst.
let unlistenIndex: UnlistenFn | null = null;
let unlistenScan: UnlistenFn | null = null;
let refreshTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleRefresh() {
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => void refresh(), 600);
}

watch(folder, () => {
  setupHidden.value = false;
  loops.value = null;
  showAll.value = false;
  scanSize.value = 0;
  scanPlan.value = null;
  void refresh();
  void checkWrite();
});

// Coming back to the app (for example after saving an email into the inbox
// folder from a mail program): look for saved messages again.
function onWindowFocus() {
  if (folder.value && !loading.value) scheduleRefresh();
}

onMounted(async () => {
  void refresh();
  void checkWrite();
  window.addEventListener('focus', onWindowFocus);
  try {
    unlistenIndex = await listen('solomd://index-updated', scheduleRefresh);
    unlistenScan = await listen<ScanStatus>('solomd://scan-progress', (e) => onScanProgress(e.payload));
    // A scan may already be running: it carries on when Home is closed.
    scan.value = await invoke<ScanStatus>('scan_status').catch(() => null);
  } catch {
    /* browser preview: no events */
  }
});
onBeforeUnmount(() => {
  window.removeEventListener('focus', onWindowFocus);
  unlistenIndex?.();
  unlistenScan?.();
  if (refreshTimer) clearTimeout(refreshTimer);
});
</script>

<template>
  <div class="home" data-testid="home-view">
    <header class="home__head">
      <h1 class="home__title">
        {{ brief ? t('home.titleFor', { day: brief.day }) : t('home.title') }}
      </h1>
      <button class="home__btn" type="button" @click="home.closeHome()">
        {{ t('home.backToNotes') }}
      </button>
    </header>

    <section v-if="writeBlocked" class="home__notice" role="alert" data-testid="home-write-blocked">
      <h2 class="home__notice-title">{{ t('home.writeBlockedTitle') }}</h2>
      <p class="home__reason">{{ t('home.writeBlockedBody') }}</p>
      <p v-if="onWindows" class="home__reason">{{ t('home.writeBlockedWindows') }}</p>
      <div class="home__row">
        <button class="home__btn" type="button" data-write="retry" @click="checkWrite">
          {{ t('home.writeBlockedRetry') }}
        </button>
      </div>
    </section>

    <HomeSetup
      v-if="folder && showSetup"
      :folder="folder"
      :turn-on="turnOnAgents"
      @changed="refresh"
      @hidden="setupHidden = true"
    />

    <section v-if="folder && newAgents.length && !showSetup" class="home__section" data-testid="home-new-agents">
      <p class="home__reason">
        {{ t('home.moreAgents', { list: newAgents.map((slug) => t('home.agentName_' + slug)).join(', ') }) }}
      </p>
      <p class="home__hint">{{ t('home.moreAgentsCost') }}</p>
      <div class="home__row">
        <button class="home__btn home__btn--primary" type="button" data-agents="on" :disabled="scanBusy" @click="turnOnAgents">
          {{ t('home.moreAgentsOn') }}
        </button>
        <button class="home__btn" type="button" data-agents="later" @click="declineNewAgents">
          {{ t('home.moreAgentsLater') }}
        </button>
      </div>
    </section>

    <p v-if="!folder" class="home__empty">{{ t('home.noFolder') }}</p>
    <p v-else-if="failed" class="home__empty">{{ t('home.failed', { error: failed }) }}</p>

    <template v-else-if="brief">
      <!-- 1. Today's brief -->
      <section class="home__section" aria-labelledby="home-brief">
        <h2 id="home-brief" class="home__h2">{{ t('home.briefHeading') }}</h2>
        <p v-if="brief.welcome_back" class="home__welcome">
          {{ t('home.welcomeBack', { n: brief.welcome_back.days_away }) }}
        </p>
        <p v-if="brief.items.length === 0" class="home__calm">{{ t('home.nothingPressing') }}</p>

        <article v-for="item in shownItems" :key="item.path + item.slot" class="home__item">
          <div class="home__slot">{{ item.heading }}</div>
          <div class="home__item-head">
            <button class="home__link" type="button" @click="openNote(item.path)">
              {{ item.title }}
            </button>
            <span v-if="item.inferred" class="home__chip" :title="t('home.inferredHint')">
              {{ t('home.inferred') }}
            </span>
          </div>
          <p class="home__reason">{{ item.reason }}</p>
          <p class="home__step">
            <span class="home__step-label">{{ t('home.nextStep') }}</span>
            {{ item.next_step }}
          </p>
          <div class="home__answers" role="group" :aria-label="t('home.fbGroup')">
            <button
              v-for="choice in feedbackChoices(item)"
              :key="choice"
              class="home__answer"
              type="button"
              :data-feedback="choice"
              :title="t('home.fbHint_' + choice)"
              :disabled="answering === item.path"
              @click="answer(item, choice)"
            >
              {{ t('home.fb_' + choice) }}
            </button>
          </div>
        </article>

        <button
          v-if="moreCount > 0 || showAll"
          class="home__more"
          type="button"
          @click="showAll = !showAll"
        >
          {{ showAll ? t('home.showFewer') : t('home.showAll', { n: moreCount }) }}
        </button>

        <div v-if="brief.calendar?.length" class="home__calendar" data-testid="home-calendar-events">
          <div class="home__slot">{{ t('home.calHeading') }}</div>
          <template v-for="day in calendarDays(brief.calendar)" :key="day.when">
            <div class="home__cal-day">{{ t(day.when === 'Today' ? 'home.calToday' : 'home.calTomorrow') }}</div>
            <ul class="home__list home__list--tight">
              <li v-for="(e, i) in day.events" :key="day.when + i" class="home__list-row">
                <span class="home__cal-title">{{ e.title }}<template v-if="e.location"> · {{ e.location }}</template></span>
                <span class="home__meta">{{ e.time }}</span>
              </li>
            </ul>
          </template>
          <p v-if="brief.calendar_more" class="home__hint">{{ t('home.calMore', { n: brief.calendar_more }) }}</p>
        </div>

        <div v-if="brief.items.length" class="home__rating" data-testid="home-brief-rating">
          <span class="home__hint">
            {{ briefRating ? t('home.rateThanks', { n: briefRating }) : t('home.rateAsk') }}
          </span>
          <span class="home__answers home__answers--inline" role="group" :aria-label="t('home.rateAsk')">
            <button
              v-for="n in 5"
              :key="n"
              class="home__answer"
              :class="{ 'home__answer--on': briefRating === n }"
              type="button"
              :data-rate="n"
              :aria-label="t('home.rateLabel', { n })"
              :aria-pressed="briefRating === n"
              @click="rateBrief(n)"
            >
              {{ n }}
            </button>
          </span>
        </div>
      </section>

      <!-- A goal that got no attention: asked about, never judged -->
      <section v-if="goalQuestions.length" class="home__section" aria-labelledby="home-goal-q" data-testid="home-goal-questions">
        <h2 id="home-goal-q" class="home__h2">{{ t('home.goalQHeading') }}</h2>
        <article v-for="goal in goalQuestions" :key="goal.path" class="home__item">
          <div class="home__item-head">
            <button class="home__link" type="button" @click="openNote(goal.path)">{{ goal.title }}</button>
          </div>
          <p class="home__reason">{{ goal.question }}</p>
          <div class="home__answers" role="group" :aria-label="t('home.goalQHeading')">
            <button
              v-for="choice in GOAL_ANSWERS"
              :key="choice"
              class="home__answer"
              type="button"
              :data-goal-answer="choice"
              :disabled="answering === goal.path"
              @click="answerGoal(goal, choice)"
            >
              {{ t('home.goalQ_' + choice) }}
            </button>
          </div>
        </article>
      </section>

      <!-- Drafts for what other people owe the user. Copied, never sent. -->
      <section v-if="followUps.length" class="home__section" aria-labelledby="home-follow" data-testid="home-follow-ups">
        <h2 id="home-follow" class="home__h2">{{ t('home.followHeading') }}</h2>
        <p class="home__hint">{{ t('home.followIntro') }}</p>
        <article v-for="item in followUps" :key="item.path" class="home__item" :data-follow-item="item.path">
          <div class="home__item-head">
            <button class="home__link" type="button" @click="openNote(item.path)">{{ item.title }}</button>
            <span class="home__chip">{{ t(item.worded ? 'home.followWorded' : 'home.followPlain') }}</span>
          </div>
          <p class="home__reason">{{ item.reason }}</p>
          <pre class="home__draft" data-follow="draft">{{ item.draft }}</pre>
          <div class="home__answers" role="group" :aria-label="t('home.followHeading')">
            <button class="home__answer home__answer--on" type="button" data-follow="copy" @click="copyDraft(item)">
              {{ t('home.follow_copy') }}
            </button>
            <button
              v-for="choice in FOLLOW_UP_ANSWERS"
              :key="choice"
              class="home__answer"
              type="button"
              :data-follow="choice"
              :disabled="answering === item.path"
              @click="answerFollowUp(item, choice)"
            >
              {{ t('home.follow_' + choice) }}
            </button>
          </div>
        </article>
      </section>

      <!-- People with something open -->
      <section v-if="people.length" class="home__section" aria-labelledby="home-people" data-testid="home-people">
        <h2 id="home-people" class="home__h2">{{ t('home.peopleHeading') }}</h2>
        <ul class="home__list">
          <li v-for="person in people" :key="person.name" class="home__person">
            <div class="home__list-row">
              <button
                class="home__link"
                type="button"
                :data-person="person.name"
                :aria-expanded="openPerson === person.name"
                @click="togglePerson(person)"
              >
                {{ person.name }}
              </button>
              <span class="home__meta">{{ personMeta(person) }}</span>
            </div>
            <div v-if="openPerson === person.name && personBrief" class="home__person-brief" data-testid="home-person-brief">
              <p v-if="personBrief.about" class="home__reason">{{ personBrief.about }}</p>
              <p class="home__hint">
                {{
                  personBrief.last_mentioned
                    ? t('home.personMentioned', { day: personBrief.last_mentioned.day, n: personBrief.mentions })
                    : t('home.personNotMentioned')
                }}
              </p>
              <template
                v-for="group in [
                  { key: 'home.personYouOwe', lines: personBrief.you_owe },
                  { key: 'home.personTheyOwe', lines: personBrief.they_owe },
                  { key: 'home.personClosed', lines: personBrief.closed },
                ]"
                :key="group.key"
              >
                <template v-if="group.lines.length">
                  <div class="home__cal-day">{{ t(group.key, { name: personBrief.name }) }}</div>
                  <ul class="home__list home__list--tight">
                    <li v-for="line in group.lines" :key="line.path" class="home__person-line">
                      <button class="home__link" type="button" @click="openNote(line.path)">{{ line.title }}</button>
                      <span class="home__hint">{{ line.note }}</span>
                    </li>
                  </ul>
                </template>
              </template>
              <button v-if="personBrief.path" class="home__more" type="button" @click="openNote(personBrief.path)">
                {{ t('home.personOpenNote') }}
              </button>
            </div>
          </li>
        </ul>
      </section>

      <!-- 2. Capture -->
      <section class="home__section" aria-labelledby="home-capture">
        <h2 id="home-capture" class="home__h2">{{ t('home.captureHeading') }}</h2>
        <textarea
          v-model="captureText"
          class="home__textarea"
          rows="3"
          :placeholder="t('home.capturePlaceholder')"
          @keydown.ctrl.enter.prevent="saveCapture"
          @keydown.meta.enter.prevent="saveCapture"
        />
        <div class="home__row">
          <button
            class="home__btn home__btn--primary"
            type="button"
            :disabled="capturing || !captureText.trim()"
            @click="saveCapture"
          >
            {{ t('home.captureSave') }}
          </button>
          <span class="home__hint">{{ t('home.captureHint') }}</span>
        </div>
        <div class="home__row">
          <button class="home__btn" type="button" data-testid="home-add-mail" :disabled="importingMail" @click="addMail">
            {{ t('home.mailAdd') }}
          </button>
          <span class="home__hint">{{ t('home.mailHint') }}</span>
        </div>
        <div class="home__row">
          <button
            class="home__btn"
            type="button"
            data-testid="home-phone"
            :aria-expanded="phonePanel"
            @click="phonePanel = !phonePanel"
          >
            {{ t('home.phoneOpen') }}
          </button>
          <span class="home__hint" data-phone="line">{{ t(phoneLine(phone)) }}</span>
        </div>
        <div v-if="phonePanel" class="home__phone" data-testid="home-phone-panel">
          <p class="home__reason">{{ t('home.phoneIntro') }}</p>
          <template v-if="phone?.enabled">
            <p v-if="phone.error" class="home__reason" data-phone="error">{{ t('home.phoneError', { error: phone.error }) }}</p>
            <template v-else-if="phone.url">
              <p class="home__hint">{{ t('home.phoneScan') }}</p>
              <svg
                v-if="phoneCode"
                class="home__qr"
                data-phone="code"
                role="img"
                :aria-label="t('home.phoneCodeLabel')"
                :viewBox="`0 0 ${phoneCode.size} ${phoneCode.size}`"
                shape-rendering="crispEdges"
              >
                <rect :width="phoneCode.size" :height="phoneCode.size" fill="#fff" />
                <path :d="phoneCode.path" fill="#000" />
              </svg>
              <code class="home__phone-link" data-phone="link">{{ phone.url }}</code>
            </template>
            <p v-else class="home__reason" data-phone="no-network">{{ t('home.phoneNoNetwork') }}</p>
            <p class="home__hint">{{ t('home.phoneWarn') }}</p>
            <div class="home__row">
              <button v-if="phone.url" class="home__btn" type="button" data-phone="copy" @click="copyPhoneLink">
                {{ t('home.phoneCopy') }}
              </button>
              <button class="home__btn" type="button" data-phone="new" :disabled="phoneBusy" @click="phoneNewLink">
                {{ t('home.phoneNewLink') }}
              </button>
              <button class="home__btn" type="button" data-phone="off" :disabled="phoneBusy" @click="phoneOff">
                {{ t('home.phoneTurnOff') }}
              </button>
            </div>
          </template>
          <template v-else>
            <p class="home__hint">{{ t('home.phoneWarn') }}</p>
            <div class="home__row">
              <button class="home__btn home__btn--primary" type="button" data-phone="on" :disabled="phoneBusy" @click="phoneOn">
                {{ t('home.phoneTurnOn') }}
              </button>
            </div>
          </template>
        </div>
      </section>

      <!-- 3. What am I forgetting? -->
      <section class="home__section" aria-labelledby="home-forgetting">
        <div class="home__row">
          <button id="home-forgetting" class="home__btn" type="button" @click="toggleLoops">
            {{ t('home.forgetting') }}
          </button>
          <span class="home__hint">
            {{ t('home.counts', { open: brief.open_commitments, past: brief.past_their_date }) }}
          </span>
        </div>
        <template v-if="loops">
          <p v-if="loops.length === 0" class="home__calm">{{ t('home.nothingOpen') }}</p>
          <ul v-else class="home__list">
            <li v-for="loop in loops" :key="loop.path" class="home__list-row">
              <button class="home__link" type="button" @click="openNote(loop.path)">
                {{ loop.title }}
              </button>
              <span class="home__meta">
                {{ due(loop) }}<template v-if="loop.person"> · {{ loop.person }}</template
                ><template v-if="loop.status === 'waiting'"> · {{ t('home.waiting') }}</template>
              </span>
            </li>
          </ul>
        </template>
      </section>

      <!-- Notes that were here before the app -->
      <section v-if="scanPlan || scan" class="home__section" aria-labelledby="home-scan" data-testid="home-scan">
        <h2 id="home-scan" class="home__h2">{{ t('home.scanHeading') }}</h2>

        <template v-if="scan && scanActive(scan)">
          <p class="home__reason">
            {{ t('home.scanRunning', { done: scan.done, total: scan.total, filed: scan.filed }) }}
          </p>
          <p v-if="scan.current" class="home__hint">{{ t('home.scanReading', { note: scan.current }) }}</p>
          <p v-if="scan.waiting" class="home__hint">{{ scan.waiting }}</p>
          <div class="home__row">
            <button class="home__btn" type="button" data-scan="stop" @click="stopScan">
              {{ t('home.scanStop') }}
            </button>
          </div>
        </template>

        <template v-else>
          <p v-if="scan && (scan.state === 'done' || scan.state === 'stopped') && scan.total" class="home__reason" data-scan="result">
            {{
              t(scan.state === 'done' ? 'home.scanDone' : 'home.scanStopped', {
                done: scan.done,
                filed: scan.filed,
              })
            }}
          </p>

          <template v-if="scanPlan && !scanPlan.has_recipe">
            <p class="home__reason">{{ t('home.scanNoRecipe') }}</p>
            <div class="home__row">
              <button
                class="home__btn home__btn--primary"
                type="button"
                data-scan="turn-on"
                :disabled="scanBusy"
                @click="turnOnAgents"
              >
                {{ t('home.scanTurnOn') }}
              </button>
            </div>
          </template>

          <p v-else-if="scanPlan && scanPlan.not_yet === 0" class="home__calm">
            {{ t('home.scanNothing', { n: scanPlan.already_done }) }}
          </p>

          <template v-else-if="scanPlan">
            <p class="home__reason">{{ t('home.scanWaiting', { n: scanPlan.not_yet }) }}</p>
            <div class="home__row" role="group" :aria-label="t('home.scanHowMany')">
              <span class="home__hint">{{ t('home.scanHowMany') }}</span>
              <button
                v-for="n in scanSizes(scanPlan.not_yet)"
                :key="n"
                class="home__answer"
                :class="{ 'home__answer--on': n === scanSize }"
                type="button"
                :data-scan-size="n"
                :aria-pressed="n === scanSize"
                @click="pickScanSize(n)"
              >
                {{ n === scanPlan.not_yet ? t('home.scanAll', { n }) : n }}
              </button>
            </div>
            <p class="home__hint" data-scan="estimate">
              {{
                t('home.scanEstimate', {
                  runs: scanPlan.runs,
                  tokens: tokensText(scanPlan.est_tokens_in + scanPlan.est_tokens_out),
                  model: scanPlan.model || scanPlan.provider,
                })
              }}
              <template v-if="costText(scanPlan.est_cost_usd)">
                {{ t('home.scanCost', { cost: costText(scanPlan.est_cost_usd) }) }}
              </template>
              <template v-else>{{ t('home.scanCostUnknown') }}</template>
            </p>
            <p v-if="scanPlan.key_missing" class="home__hint">{{ t('home.scanNoKey') }}</p>
            <div class="home__row">
              <button
                class="home__btn home__btn--primary"
                type="button"
                data-scan="start"
                :disabled="scanBusy || scanPlan.key_missing || !scanPlan.runs"
                @click="startScan"
              >
                {{ t('home.scanStart', { n: scanPlan.runs }) }}
              </button>
              <span v-if="scanPlan.too_large" class="home__hint">
                {{ t('home.scanTooLarge', { n: scanPlan.too_large }) }}
              </span>
            </div>
          </template>
        </template>
      </section>

      <!-- 4. Review queue -->
      <section v-if="review.length" class="home__section" aria-labelledby="home-review">
        <h2 id="home-review" class="home__h2">{{ t('home.reviewHeading', { n: review.length }) }}</h2>
        <p class="home__hint">{{ t('home.reviewHint') }}</p>
        <article v-for="item in review" :key="item.path" class="home__item">
          <div class="home__item-head">
            <button class="home__link" type="button" @click="openNote(item.path)">
              {{ item.title }}
            </button>
            <span v-if="item.proposed" class="home__chip">{{ item.proposed }}</span>
          </div>
          <blockquote v-if="item.source_quote" class="home__quote">{{ item.source_quote }}</blockquote>
          <p class="home__reason">{{ t('home.reviewReason', { reason: item.reason ?? '' }) }}</p>
          <div class="home__row">
            <button
              class="home__btn home__btn--primary"
              type="button"
              :disabled="resolving === item.path"
              @click="resolve(item, 'accept')"
            >
              {{ t('home.reviewAccept') }}
            </button>
            <button
              class="home__btn"
              type="button"
              :disabled="resolving === item.path"
              @click="resolve(item, 'dismiss')"
            >
              {{ t('home.reviewDismiss') }}
            </button>
          </div>
        </article>
      </section>
    </template>

    <p v-else-if="loading" class="home__empty">{{ t('home.loading') }}</p>

    <section v-if="folder && calendar" class="home__section" aria-labelledby="home-cal" data-testid="home-calendar">
      <h2 id="home-cal" class="home__h2">{{ t('home.calSetupHeading') }}</h2>
      <template v-if="calendar.connected">
        <p class="home__reason" data-calendar="on">
          {{ t('home.calOn', { host: calendar.host ?? '', today: calendar.today.length, tomorrow: calendar.tomorrow.length }) }}
        </p>
        <p v-if="calendar.error" class="home__hint" data-calendar="error">{{ t('home.calError', { error: calendar.error }) }}</p>
        <div class="home__row">
          <button class="home__btn" type="button" data-calendar="remove" :disabled="calendarBusy" @click="disconnectCalendar">
            {{ t('home.calRemove') }}
          </button>
        </div>
      </template>
      <template v-else-if="!calendarForm">
        <p class="home__reason" data-calendar="off">{{ t('home.calOff') }}</p>
        <div class="home__row">
          <button class="home__btn" type="button" data-calendar="open" @click="calendarForm = true">
            {{ t('home.calConnect') }}
          </button>
        </div>
      </template>
      <template v-else>
        <label class="home__hint" for="home-cal-address">{{ t('home.calAddress') }}</label>
        <input
          id="home-cal-address"
          v-model="calendarAddress"
          class="home__textarea home__input"
          type="text"
          autocomplete="off"
          spellcheck="false"
          data-calendar="address"
          placeholder="https://…/basic.ics"
          @keydown.enter.prevent="connectCalendar"
        />
        <p class="home__hint">{{ t('home.calHelp') }}</p>
        <p v-if="calendarError" class="home__reason" data-calendar="form-error">{{ calendarError }}</p>
        <div class="home__row">
          <button
            class="home__btn home__btn--primary"
            type="button"
            data-calendar="save"
            :disabled="calendarBusy || !calendarAddress.trim()"
            @click="connectCalendar"
          >
            {{ t('home.calSave') }}
          </button>
          <button class="home__btn" type="button" data-calendar="cancel" @click="calendarForm = false; calendarError = ''">
            {{ t('home.calCancel') }}
          </button>
        </div>
      </template>
    </section>

    <p v-if="hasVerdicts(summary)" class="home__summary">
      {{
        t('home.summary', {
          found: summary.agent_found,
          right: summary.kept + summary.let_go,
          wrong: summary.wrong,
        })
      }}
    </p>

    <footer class="home__foot">
      <button class="home__more" type="button" data-testid="home-open-trust" @click="openTrust">
        {{ t('home.trustLink') }}
      </button>
      <label class="home__toggle">
        <input v-model="onLaunch" type="checkbox" />
        {{ t('home.showOnLaunch') }}
      </label>
    </footer>
  </div>
</template>

<style scoped>
.home {
  height: 100%;
  overflow-y: auto;
  padding: 28px clamp(16px, 6vw, 72px) 40px;
  color: var(--text);
  background: var(--bg);
}
.home > * {
  max-width: 720px;
  margin-left: auto;
  margin-right: auto;
}
.home__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 8px;
}
.home__title {
  font-size: 20px;
  font-weight: 600;
  margin: 0;
}
.home__section {
  margin-top: 26px;
}
.home__h2 {
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--text-muted);
  margin: 0 0 10px;
}
.home__notice {
  margin-top: 16px;
  padding: 12px 14px;
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-left: 3px solid var(--accent, var(--text-muted));
  border-radius: 8px;
}
.home__notice-title {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
}
.home__item {
  padding: 12px 14px;
  margin-bottom: 10px;
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.home__slot {
  font-size: 11px;
  color: var(--text-faint);
  margin-bottom: 4px;
}
.home__item-head {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.home__link {
  padding: 0;
  border: 0;
  background: none;
  color: var(--text);
  font: inherit;
  font-size: 14px;
  font-weight: 600;
  text-align: left;
  cursor: pointer;
}
.home__link:hover {
  text-decoration: underline;
}
.home__chip {
  font-size: 10px;
  padding: 1px 6px;
  border: 1px solid var(--border);
  border-radius: 999px;
  color: var(--text-muted);
}
.home__reason {
  margin: 6px 0 0;
  font-size: 13px;
  line-height: 1.5;
  color: var(--text-muted);
}
.home__step {
  margin: 6px 0 0;
  font-size: 13px;
  line-height: 1.5;
}
.home__step-label {
  color: var(--text-faint);
  margin-right: 4px;
}
.home__answers {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  margin-top: 10px;
}
.home__answer {
  padding: 2px 10px;
  font: inherit;
  font-size: 11px;
  color: var(--text-muted);
  background: transparent;
  border: 1px solid var(--border);
  border-radius: 999px;
  cursor: pointer;
}
.home__answer:hover:not(:disabled) {
  color: var(--text);
  border-color: var(--text-muted);
}
.home__answer--on {
  color: var(--text);
  border-color: var(--accent, var(--text-muted));
}
.home__answer:disabled {
  opacity: 0.5;
  cursor: default;
}
.home__summary {
  margin-top: 26px;
  font-size: 11px;
  color: var(--text-faint);
}
.home__quote {
  margin: 8px 0 0;
  padding-left: 10px;
  border-left: 2px solid var(--border);
  font-size: 13px;
  color: var(--text-muted);
}
.home__welcome,
.home__calm,
.home__empty {
  font-size: 13px;
  line-height: 1.6;
  color: var(--text-muted);
  margin: 0 0 10px;
}
.home__empty {
  margin-top: 24px;
}
.home__textarea {
  width: 100%;
  box-sizing: border-box;
  padding: 8px 10px;
  font: inherit;
  font-size: 13px;
  line-height: 1.5;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
  resize: vertical;
}
.home__row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  margin-top: 8px;
}
.home__btn {
  padding: 5px 12px;
  font: inherit;
  font-size: 12px;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
  cursor: pointer;
}
.home__btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.home__btn--primary {
  border-color: var(--accent, var(--border));
  color: var(--accent, var(--text));
}
.home__more {
  padding: 0;
  border: 0;
  background: none;
  font: inherit;
  font-size: 12px;
  color: var(--text-muted);
  cursor: pointer;
}
.home__more:hover {
  text-decoration: underline;
}
.home__hint {
  font-size: 11px;
  color: var(--text-faint);
}
.home__list {
  list-style: none;
  padding: 0;
  margin: 10px 0 0;
}
.home__list-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 0;
  border-bottom: 1px solid var(--border);
}
.home__list-row .home__link {
  font-weight: 500;
  font-size: 13px;
}
.home__meta {
  font-size: 11px;
  color: var(--text-faint);
  white-space: nowrap;
}
.home__calendar {
  margin-top: 18px;
}
.home__cal-day {
  margin-top: 10px;
  font-size: 11px;
  color: var(--text-faint);
}
.home__cal-title {
  font-size: 13px;
  min-width: 0;
  overflow-wrap: anywhere;
}
.home__list--tight {
  margin-top: 2px;
}
.home__draft {
  margin: 10px 0 0;
  padding: 10px 12px;
  font: inherit;
  font-size: 13px;
  line-height: 1.55;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.home__person {
  list-style: none;
}
.home__person-brief {
  padding: 8px 0 12px 12px;
  border-left: 2px solid var(--border);
  margin: 6px 0 8px;
}
.home__person-line {
  display: flex;
  flex-direction: column;
  gap: 2px;
  padding: 5px 0;
}
.home__person-line .home__link {
  font-size: 13px;
  text-align: left;
}
.home__input {
  margin-top: 6px;
  resize: none;
}
.home__rating {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  margin-top: 16px;
}
.home__answers--inline {
  margin-top: 0;
}
.home__phone {
  margin-top: 10px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: 8px;
}
.home__qr {
  display: block;
  width: 190px;
  height: 190px;
  margin: 10px 0 8px;
  border-radius: 6px;
}
.home__phone-link {
  display: block;
  font-size: 12px;
  color: var(--text-muted);
  overflow-wrap: anywhere;
  user-select: all;
}
.home__foot {
  margin-top: 32px;
}
.home__toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 11px;
  color: var(--text-faint);
  cursor: pointer;
}
</style>
