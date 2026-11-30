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
import { useI18n } from '../i18n';
import {
  HOME_ON_LAUNCH_KEY,
  absolutePath,
  duePhrase,
  feedbackChoices,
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
const answering = ref('');
const onLaunch = ref(homeOnLaunch((k) => localStorage.getItem(k)));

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
    const [b, r, s] = await Promise.all([
      brain<Brief>('get_daily_brief'),
      brain<{ review: ReviewItem[] }>('list_review_queue'),
      invoke<FeedbackSummary>('brain_feedback_summary', { workspace: folder.value }).catch(() => null),
    ]);
    brief.value = b;
    review.value = r.review ?? [];
    summary.value = s;
    if (loops.value) await loadLoops();
    failed.value = '';
  } catch (e) {
    failed.value = String(e);
  } finally {
    loading.value = false;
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
let refreshTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleRefresh() {
  if (refreshTimer) clearTimeout(refreshTimer);
  refreshTimer = setTimeout(() => void refresh(), 600);
}

watch(folder, () => {
  loops.value = null;
  showAll.value = false;
  void refresh();
});

onMounted(async () => {
  void refresh();
  try {
    unlistenIndex = await listen('solomd://index-updated', scheduleRefresh);
  } catch {
    /* browser preview: no events */
  }
});
onBeforeUnmount(() => {
  unlistenIndex?.();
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
