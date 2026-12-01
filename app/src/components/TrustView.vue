<script setup lang="ts">
/**
 * Prodigy Brain — the trust page ("What the agents did").
 *
 * A center-pane overlay like Home. Three parts:
 *   1. where text from this folder went (provider, model, how much, what
 *      it cost), with the last 7 days said in one line;
 *   2. what is kept away from AI: the folders the user excluded and the
 *      notes marked `ai: never`, both editable here;
 *   3. every run, newest first: what it sent, what it wrote, how it ended,
 *      and Undo where a run wrote directly.
 *
 * No model is involved in anything shown here. The facts come from
 * `trust_report`, which reads the records the app keeps beside each run.
 * Changing what is private goes through commands that are for this screen
 * only; no agent tool can do it.
 */
import { computed, onMounted, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useWorkspaceStore } from '../stores/workspace';
import { useWorkspaceIndexStore } from '../stores/workspaceIndex';
import { useToastsStore } from '../stores/toasts';
import { useFiles } from '../composables/useFiles';
import { useTrustView } from '../composables/useTrustView';
import { useI18n } from '../i18n';
import { absolutePath, costText, tokensText } from '../lib/home';
import { outsideSummary } from '../lib/outside';
import { percent, targetsMet } from '../lib/trust';
import OutsideTools from './OutsideTools.vue';
import {
  TRUST_FIRST,
  durationText,
  folderToAdd,
  runOutcome,
  sentKey,
  type PrivacySummary,
  type TrustReport,
  type TrustRun,
} from '../lib/trust';

const { t } = useI18n();
const workspace = useWorkspaceStore();
const index = useWorkspaceIndexStore();
const toasts = useToastsStore();
const files = useFiles();
const trust = useTrustView();

const folder = computed(() => workspace.currentFolder);
const report = ref<TrustReport | null>(null);
const failed = ref('');
const loading = ref(false);
const shown = ref(TRUST_FIRST);
const newFolder = ref('');
const busy = ref('');
// The numbers as text: shown before anything is copied.
const showShare = ref(false);
const targets = computed(() => (report.value ? targetsMet(report.value.numbers, report.value.run_numbers) : null));

function targetKey(met: boolean | null): string {
  return met === null ? 'home.numTargetOpen' : met ? 'home.numTargetMet' : 'home.numTargetBelow';
}

async function copyNumbers() {
  if (!report.value) return;
  try {
    await navigator.clipboard.writeText(report.value.share_text);
    toasts.success(t('home.numShareCopied'));
  } catch (e) {
    toasts.error(String(e));
  }
}

async function refresh() {
  if (!folder.value) {
    report.value = null;
    return;
  }
  loading.value = true;
  try {
    report.value = await invoke<TrustReport>('trust_report', { workspace: folder.value });
    failed.value = '';
  } catch (e) {
    failed.value = String(e);
  } finally {
    loading.value = false;
  }
}

const runs = computed(() => (report.value?.runs ?? []).slice(0, shown.value));
const hiddenRuns = computed(() => Math.max(0, (report.value?.runs.length ?? 0) - shown.value));
const candidate = computed(() => folderToAdd(newFolder.value, report.value?.privacy.exclude ?? []));

function when(run: TrustRun): string {
  return new Date(run.started_at * 1000).toLocaleString(undefined, {
    weekday: 'short',
    day: 'numeric',
    month: 'short',
    hour: '2-digit',
    minute: '2-digit',
  });
}

function outcome(run: TrustRun): string {
  const o = runOutcome(run);
  return t(o.key, { why: o.why });
}

function usage(run: TrustRun): string {
  const parts = [t('home.trustTokens', { n: tokensText(run.tokens_in + run.tokens_out) })];
  const cost = costText(run.cost_usd);
  if (cost) parts.push(cost);
  const time = durationText(run.seconds);
  if (time) parts.push(time);
  return parts.join(' · ');
}

function openNote(rel: string) {
  if (!folder.value) return;
  const path = absolutePath(folder.value, rel, index.entries.map((e) => e.path));
  void files.openPath(path, { bypassNewWindow: true });
}

async function setFolders(list: string[]) {
  if (!folder.value || !report.value) return;
  busy.value = 'folders';
  try {
    report.value.privacy = await invoke<PrivacySummary>('brain_privacy_set_folders', {
      workspace: folder.value,
      folders: list,
    });
  } catch (e) {
    toasts.error(String(e));
  } finally {
    busy.value = '';
  }
}

async function addFolder() {
  if (!candidate.value || !report.value) return;
  await setFolders([...report.value.privacy.exclude, candidate.value]);
  newFolder.value = '';
}

async function removeFolder(name: string) {
  if (!report.value) return;
  await setFolders(report.value.privacy.exclude.filter((f) => f !== name));
}

async function unmark(path: string) {
  if (!folder.value) return;
  busy.value = path;
  try {
    await invoke('brain_privacy_mark', { workspace: folder.value, path, private: false });
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    busy.value = '';
  }
}

async function undo(run: TrustRun) {
  if (!folder.value || busy.value) return;
  if (!window.confirm(t('home.trustUndoConfirm'))) return;
  busy.value = run.run_id;
  try {
    const out = await invoke<{ removed: string[]; restored: string[]; skipped: string[] }>('recipes_undo_run', {
      workspace: folder.value,
      runId: run.run_id,
    });
    toasts.success(t('home.trustUndoDone', { n: out.removed.length + out.restored.length }));
    await refresh();
  } catch (e) {
    toasts.error(String(e));
  } finally {
    busy.value = '';
  }
}

watch(folder, () => {
  shown.value = TRUST_FIRST;
  void refresh();
});
onMounted(() => void refresh());
</script>

<template>
  <div class="trust" data-testid="trust-view">
    <header class="trust__head">
      <h1 class="trust__title">{{ t('home.trustTitle') }}</h1>
      <div class="trust__row trust__row--tight">
        <button class="trust__btn" type="button" data-trust="refresh" :disabled="loading" @click="refresh">
          {{ t('home.trustRefresh') }}
        </button>
        <button class="trust__btn" type="button" @click="trust.closeTrust()">
          {{ t('home.trustBack') }}
        </button>
      </div>
    </header>
    <p class="trust__intro">{{ t('home.trustIntro') }}</p>

    <p v-if="!folder" class="trust__calm">{{ t('home.noFolder') }}</p>
    <p v-else-if="failed" class="trust__calm">{{ t('home.trustFailedLoad', { error: failed }) }}</p>

    <template v-else-if="report">
      <!-- 1. Where text went -->
      <section class="trust__section" aria-labelledby="trust-where" data-testid="trust-where">
        <h2 id="trust-where" class="trust__h2">{{ t('home.trustWhereHeading') }}</h2>
        <p v-if="report.week.runs === 0" class="trust__calm" data-trust="week">{{ t('home.trustWeekNone') }}</p>
        <p v-else class="trust__line" data-trust="week">
          {{
            t(costText(report.week.cost_usd) ? 'home.trustWeek' : 'home.trustWeekNoCost', {
              runs: report.week.runs,
              notes: report.week.notes,
              cost: costText(report.week.cost_usd),
            })
          }}
        </p>
        <p v-if="report.destinations.length === 0" class="trust__calm">{{ t('home.trustWhereNone') }}</p>
        <ul v-else class="trust__list">
          <li v-for="d in report.destinations" :key="d.provider + d.model" class="trust__list-row" data-trust="destination">
            <span class="trust__strong">{{ d.provider }} · {{ d.model }}</span>
            <span v-if="d.local" class="trust__chip">{{ t('home.trustLocal') }}</span>
            <span class="trust__meta">
              {{ t('home.trustWhereRow', { runs: d.runs, notes: d.notes }) }}<template v-if="costText(d.cost_usd)"
                > · {{ costText(d.cost_usd) }}</template
              >
            </span>
          </li>
        </ul>
        <p v-if="report.all.secrets_removed > 0" class="trust__hint" data-trust="secrets">
          {{ t('home.trustSecrets', { n: report.all.secrets_removed }) }}
        </p>
      </section>

      <!-- How it is going, as counts -->
      <section v-if="report.numbers && targets" class="trust__section" aria-labelledby="trust-numbers" data-testid="trust-numbers">
        <h2 id="trust-numbers" class="trust__h2">{{ t('home.trustNumbersHeading') }}</h2>
        <p class="trust__calm">{{ t('home.trustNumbersIntro') }}</p>
        <ul class="trust__list">
          <li class="trust__list-row" data-number="found">
            <span class="trust__line">{{
              t('home.numFound', {
                found: report.numbers.agent_found,
                kept: report.numbers.kept,
                let_go: report.numbers.let_go,
                wrong: report.numbers.wrong,
                open: report.numbers.not_judged,
              })
            }}</span>
          </li>
          <li class="trust__list-row" data-number="right">
            <span class="trust__line">{{
              report.numbers.precision === undefined
                ? t('home.numRightNone')
                : t('home.numRight', { pct: percent(report.numbers.precision) })
            }}</span>
            <span class="trust__chip" :class="{ 'trust__chip--warn': targets.right === false }">
              {{ t('home.numTarget', { t: '90%' }) }} · {{ t(targetKey(targets.right)) }}
            </span>
          </li>
          <li class="trust__list-row" data-number="proposals">
            <span class="trust__line">{{
              t('home.numProposals', {
                total: report.numbers.proposals_accepted + report.numbers.proposals_dismissed + report.numbers.proposals_waiting,
                accepted: report.numbers.proposals_accepted,
                dismissed: report.numbers.proposals_dismissed,
                waiting: report.numbers.proposals_waiting,
              })
            }}</span>
            <span class="trust__chip" :class="{ 'trust__chip--warn': targets.proposals === false }">
              {{ t('home.numTarget', { t: '25%' }) }} · {{ t(targetKey(targets.proposals)) }}
            </span>
          </li>
          <li class="trust__list-row" data-number="briefs">
            <span class="trust__line">
              {{ t('home.numBriefs', { briefs: report.numbers.briefs, days: report.numbers.brief_days_lately }) }}
              {{
                report.numbers.brief_rating === undefined
                  ? t('home.numRatingNone')
                  : t('home.numRating', { avg: report.numbers.brief_rating, n: report.numbers.briefs_rated })
              }}
            </span>
            <span class="trust__chip" :class="{ 'trust__chip--warn': targets.rating === false }">
              {{ t('home.numTarget', { t: '4+' }) }} · {{ t(targetKey(targets.rating)) }}
            </span>
          </li>
          <li class="trust__list-row" data-number="first">
            <span class="trust__line">{{
              report.run_numbers.minutes_to_first_brief === null
                ? t('home.numFirstNone')
                : t('home.numFirst', { m: report.run_numbers.minutes_to_first_brief })
            }}</span>
            <span class="trust__chip" :class="{ 'trust__chip--warn': targets.first === false }">
              {{ t('home.numTarget', { t: '10 min' }) }} · {{ t(targetKey(targets.first)) }}
            </span>
          </li>
          <li class="trust__list-row" data-number="habit">
            <span class="trust__line">{{
              t('home.numHabit', {
                reviews: report.numbers.weekly_reviews,
                sent: report.numbers.follow_ups_sent,
                acted: report.numbers.opportunities_acted,
                found: report.numbers.opportunities_found,
              })
            }}</span>
          </li>
          <li class="trust__list-row" data-number="runs">
            <span class="trust__line">{{
              t('home.numRuns', {
                runs: report.run_numbers.runs,
                stopped: report.run_numbers.stopped,
                failed: report.run_numbers.failed,
                undone: report.run_numbers.undone,
              })
            }}</span>
          </li>
        </ul>
        <div class="trust__row">
          <button class="trust__btn" type="button" data-number="show" @click="showShare = !showShare">
            {{ t(showShare ? 'home.numShareHide' : 'home.numShareShow') }}
          </button>
        </div>
        <template v-if="showShare">
          <p class="trust__hint">{{ t('home.numShareNote') }}</p>
          <pre class="trust__share" data-number="text">{{ report.share_text }}</pre>
          <div class="trust__row">
            <button class="trust__btn" type="button" data-number="copy" @click="copyNumbers">{{ t('home.numShareCopy') }}</button>
          </div>
        </template>
      </section>

      <!-- Tools outside the app that agents may use -->
      <OutsideTools :used="report.outside ?? []" />

      <!-- 2. Kept away from AI -->
      <section class="trust__section" aria-labelledby="trust-private" data-testid="trust-private">
        <h2 id="trust-private" class="trust__h2">{{ t('home.trustPrivacyHeading') }}</h2>
        <p class="trust__line">{{ t('home.trustPrivacyIntro') }}</p>

        <p v-if="report.privacy.exclude.length === 0" class="trust__calm">{{ t('home.trustFoldersNone') }}</p>
        <ul v-else class="trust__list">
          <li v-for="name in report.privacy.exclude" :key="name" class="trust__list-row" data-trust="folder">
            <span class="trust__strong">{{ name }}</span>
            <button class="trust__more" type="button" :disabled="busy === 'folders'" @click="removeFolder(name)">
              {{ t('home.trustFolderRemove') }}
            </button>
          </li>
        </ul>
        <p v-if="report.privacy.exclude.length" class="trust__hint">
          {{ t('home.trustFolderCount', { n: report.privacy.in_folders }) }}
        </p>
        <form class="trust__row" @submit.prevent="addFolder">
          <input
            v-model="newFolder"
            class="trust__input"
            type="text"
            data-trust="new-folder"
            :placeholder="t('home.trustFolderPlaceholder')"
            :aria-label="t('home.trustFolderPlaceholder')"
          />
          <button class="trust__btn" type="submit" data-trust="add-folder" :disabled="!candidate || busy === 'folders'">
            {{ t('home.trustFolderAdd') }}
          </button>
        </form>

        <template v-if="report.privacy.marked.length">
          <h3 class="trust__h3">{{ t('home.trustMarkedHeading', { n: report.privacy.marked.length }) }}</h3>
          <ul class="trust__list">
            <li v-for="path in report.privacy.marked" :key="path" class="trust__list-row" data-trust="marked">
              <button class="trust__link" type="button" @click="openNote(path)">{{ path }}</button>
              <button class="trust__more" type="button" :disabled="busy === path" @click="unmark(path)">
                {{ t('home.trustMarkedRemove') }}
              </button>
            </li>
          </ul>
        </template>
      </section>

      <!-- 3. Every run -->
      <section class="trust__section" aria-labelledby="trust-runs" data-testid="trust-runs">
        <h2 id="trust-runs" class="trust__h2">{{ t('home.trustRunsHeading') }}</h2>
        <p v-if="report.runs.length === 0" class="trust__calm">{{ t('home.trustRunsNone') }}</p>

        <article v-for="run in runs" :key="run.run_id" class="trust__run" :data-run="run.run_id">
          <div class="trust__run-head">
            <span class="trust__strong">{{ run.agent || t('home.trustChat') }}</span>
            <span class="trust__meta">{{ when(run) }}</span>
            <span class="trust__chip" :class="{ 'trust__chip--warn': run.status !== 'ok' && !run.undone }" data-trust="outcome">
              {{ outcome(run) }}
            </span>
          </div>
          <p class="trust__meta">{{ run.provider }} · {{ run.model }} · {{ usage(run) }}</p>

          <p class="trust__line" data-trust="sent">{{ t(sentKey(run), { n: run.notes_sent.length }) }}</p>
          <ul v-if="run.notes_sent.length && !run.local" class="trust__notes">
            <li v-for="note in run.notes_sent" :key="note">
              <button class="trust__link trust__link--plain" type="button" @click="openNote(note)">{{ note }}</button>
            </li>
          </ul>
          <p v-if="run.secrets_removed > 0" class="trust__hint" data-trust="removed">
            {{ t('home.trustRemoved', { n: run.secrets_removed }) }}
          </p>
          <p v-if="run.outside_calls?.length" class="trust__line" data-trust="outside">
            {{ t('home.trustOutsideRun', { list: outsideSummary(run.outside_calls) }) }}
          </p>

          <template v-if="run.wrote.length">
            <p class="trust__line">{{ t('home.trustWrote') }}</p>
            <ul class="trust__notes" data-trust="wrote">
              <li v-for="note in run.wrote" :key="note">
                <button class="trust__link trust__link--plain" type="button" @click="openNote(note)">{{ note }}</button>
              </li>
            </ul>
          </template>

          <div v-if="run.can_undo" class="trust__row">
            <button class="trust__btn" type="button" data-trust="undo" :disabled="busy === run.run_id" @click="undo(run)">
              {{ t('home.trustUndo') }}
            </button>
          </div>
        </article>

        <button v-if="hiddenRuns > 0" class="trust__more" type="button" data-trust="more" @click="shown += 50">
          {{ t('home.trustShowMore', { n: hiddenRuns }) }}
        </button>
        <p v-if="report.more > 0 && hiddenRuns === 0" class="trust__hint">
          {{ t('home.trustOlder', { n: report.more }) }}
        </p>
      </section>
    </template>

    <p v-else-if="loading" class="trust__calm">{{ t('home.loading') }}</p>
  </div>
</template>

<style scoped>
.trust {
  height: 100%;
  overflow-y: auto;
  padding: 28px clamp(16px, 6vw, 72px) 40px;
  color: var(--text);
  background: var(--bg);
}
.trust > * {
  max-width: 720px;
  margin-left: auto;
  margin-right: auto;
}
.trust__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 8px;
}
.trust__title {
  font-size: 20px;
  font-weight: 600;
  margin: 0;
}
.trust__intro,
.trust__calm,
.trust__line {
  font-size: 13px;
  line-height: 1.6;
  color: var(--text-muted);
  margin: 6px auto 0;
}
.trust__line {
  color: var(--text);
}
.trust__section {
  margin-top: 26px;
}
.trust__h2 {
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--text-muted);
  margin: 0 0 8px;
}
.trust__h3 {
  font-size: 13px;
  font-weight: 600;
  margin: 16px 0 0;
}
.trust__row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
  margin-top: 10px;
}
.trust__row--tight {
  margin-top: 0;
}
.trust__list,
.trust__notes {
  list-style: none;
  padding: 0;
  margin: 8px 0 0;
}
.trust__notes {
  padding-left: 14px;
  margin-top: 4px;
}
.trust__list-row {
  display: flex;
  align-items: baseline;
  gap: 10px;
  flex-wrap: wrap;
  padding: 5px 0;
  border-bottom: 1px solid var(--border);
}
.trust__strong {
  font-size: 13px;
  font-weight: 600;
}
.trust__meta,
.trust__hint {
  font-size: 12px;
  color: var(--text-muted);
  margin: 4px 0 0;
}
.trust__hint {
  font-size: 11px;
  color: var(--text-faint);
}
.trust__chip {
  font-size: 10px;
  padding: 1px 6px;
  border: 1px solid var(--border);
  border-radius: 999px;
  color: var(--text-muted);
}
.trust__share {
  margin: 8px 0 0;
  padding: 10px 12px;
  font: inherit;
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.trust__chip--warn {
  color: var(--text);
  border-color: var(--text-muted);
}
.trust__run {
  padding: 12px 14px;
  margin-bottom: 10px;
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.trust__run-head {
  display: flex;
  align-items: baseline;
  gap: 10px;
  flex-wrap: wrap;
}
.trust__btn {
  padding: 5px 12px;
  font: inherit;
  font-size: 12px;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
  cursor: pointer;
}
.trust__btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.trust__input {
  flex: 1 1 220px;
  min-width: 0;
  padding: 5px 8px;
  font: inherit;
  font-size: 13px;
  color: var(--text);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.trust__link,
.trust__more {
  padding: 0;
  border: 0;
  background: none;
  font: inherit;
  cursor: pointer;
}
.trust__link {
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
  text-align: left;
}
.trust__link--plain {
  font-weight: 400;
  font-size: 12px;
  color: var(--text-muted);
}
.trust__more {
  font-size: 12px;
  color: var(--text-muted);
}
.trust__link:hover,
.trust__more:hover {
  text-decoration: underline;
}
.trust__more:disabled {
  opacity: 0.5;
  cursor: default;
  text-decoration: none;
}
</style>
