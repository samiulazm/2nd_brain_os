<script setup lang="ts">
/**
 * Prodigy Brain — the setup panel at the top of Home.
 *
 * Shown for a folder until its three required steps are done, or the user
 * hides it:
 *   1. goals: one to three, in the user's words, and (optionally) what they
 *      keep losing track of;
 *   2. a model: opens the existing connection wizard, so the key is typed
 *      there and nowhere else;
 *   3. the agents: the commitment catcher and the daily brief, installed
 *      into the folder;
 * plus one offer that is never required: start when the user signs in.
 *
 * It asks for nothing it can find out itself, and every step that is
 * already done says so instead of asking again.
 */
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useSettingsStore } from '../stores/settings';
import { useToastsStore } from '../stores/toasts';
import { useI18n } from '../i18n';
import {
  STARTER_RECIPES,
  cleanGoals,
  markSetupSeen,
  setupComplete,
  type SetupState,
} from '../lib/home';

const props = defineProps<{
  folder: string;
  /** Installs the catcher and the brief; shared with the scan section. */
  turnOn: () => Promise<void>;
}>();
const emit = defineEmits<{ (e: 'changed'): void; (e: 'hidden'): void }>();

const { t } = useI18n();
const settings = useSettingsStore();
const toasts = useToastsStore();

const state = ref<SetupState | null>(null);
const goalNames = ref<string[]>([]);
const goalInputs = ref(['', '', '']);
const losing = ref('');
const saving = ref(false);

async function load() {
  const folder = props.folder;
  try {
    const [setup, recipes, key, presence] = await Promise.all([
      invoke<{ goals: { title: string }[] }>('brain_setup_state', { workspace: folder }),
      invoke<{ slug: string }[]>('recipes_list', { workspace: folder }).catch(() => []),
      // A local model needs no key.
      settings.aiProvider === 'ollama'
        ? Promise.resolve(true)
        : invoke<boolean>('ai_has_key', { provider: settings.aiProvider }).catch(() => false),
      invoke<{ keep_running: boolean; start_at_login: boolean }>('presence_get').catch(() => null),
    ]);
    if (folder !== props.folder) return;
    const slugs = new Set(recipes.map((r) => r.slug));
    goalNames.value = setup.goals.map((g) => g.title);
    state.value = {
      goals: setup.goals.length,
      modelConnected: key,
      agentsOn: STARTER_RECIPES.every((stem) => slugs.has(stem.replace(/^\d+-/, ''))),
      startAtLogin: presence ? presence.start_at_login : null,
    };
    if (setupComplete(state.value)) markSetupSeen(props.folder, (k, v) => localStorage.setItem(k, v));
  } catch {
    state.value = null; // a build without these commands: show nothing
  }
}

const ready = computed(() => state.value !== null);
const goalsToSave = computed(() => cleanGoals(goalInputs.value));

async function saveGoals() {
  if (saving.value || goalsToSave.value.length === 0) return;
  saving.value = true;
  try {
    for (const title of goalsToSave.value) {
      await invoke('brain_create_goal', { workspace: props.folder, title, why: null });
    }
    if (losing.value.trim()) {
      await invoke('brain_save_profile', { workspace: props.folder, text: losing.value });
    }
    toasts.success(t('home.setupGoalsSaved'));
    goalInputs.value = ['', '', ''];
    await load();
    emit('changed');
  } catch (e) {
    toasts.error(String(e));
  } finally {
    saving.value = false;
  }
}

function connectModel() {
  // The app's own wizard: provider, key, and a test of the key.
  window.dispatchEvent(new Event('solomd:open-agent-wizard'));
}

async function turnOnAgents() {
  if (saving.value) return;
  saving.value = true;
  try {
    await props.turnOn();
    await load();
    emit('changed');
  } finally {
    saving.value = false;
  }
}

async function setStartAtLogin(on: boolean) {
  if (saving.value) return;
  saving.value = true;
  try {
    const current = await invoke<Record<string, unknown>>('presence_get');
    const { start_at_login: _drop, ...rest } = current;
    // Starting at login is only useful if the app then stays in the tray.
    const next = await invoke<{ start_at_login: boolean }>('presence_set', {
      settings: on ? { ...rest, keep_running: true } : rest,
      startAtLogin: on,
    });
    if (state.value) state.value = { ...state.value, startAtLogin: next.start_at_login };
  } catch (e) {
    toasts.error(String(e));
  } finally {
    saving.value = false;
  }
}

function hide() {
  markSetupSeen(props.folder, (k, v) => localStorage.setItem(k, v));
  emit('hidden');
}

// The model is connected in another window (the wizard), so look again
// while that step is still open.
let timer: ReturnType<typeof setInterval> | null = null;
onMounted(() => {
  void load();
  timer = setInterval(() => {
    if (state.value && !state.value.modelConnected) void load();
  }, 4000);
});
onBeforeUnmount(() => {
  if (timer) clearInterval(timer);
});
watch(
  () => [props.folder, settings.aiProvider],
  () => void load(),
);
</script>

<template>
  <section v-if="ready && state" class="setup" data-testid="home-setup" aria-labelledby="home-setup-h">
    <header class="setup__head">
      <h2 id="home-setup-h" class="setup__title">{{ t('home.setupHeading') }}</h2>
      <button class="setup__hide" type="button" data-setup="hide" @click="hide">
        {{ setupComplete(state) ? t('home.setupDone') : t('home.setupHide') }}
      </button>
    </header>
    <p class="setup__intro">{{ t('home.setupIntro') }}</p>

    <!-- 1. Goals -->
    <div class="setup__step" :data-done="state.goals > 0" data-step="goals">
      <div class="setup__mark" aria-hidden="true">{{ state.goals > 0 ? '✓' : '1' }}</div>
      <div class="setup__body">
        <div class="setup__name">{{ t('home.setupGoals') }}</div>
        <p v-if="state.goals > 0" class="setup__text">{{ goalNames.join(' · ') }}</p>
        <template v-else>
          <p class="setup__text">{{ t('home.setupGoalsHint') }}</p>
          <input
            v-for="(_, i) in goalInputs"
            :key="i"
            v-model="goalInputs[i]"
            class="setup__input"
            type="text"
            maxlength="160"
            :placeholder="t('home.setupGoalPlaceholder' + (i + 1))"
            :aria-label="t('home.setupGoalLabel', { n: i + 1 })"
          />
          <label class="setup__label" for="home-setup-losing">{{ t('home.setupLosing') }}</label>
          <textarea
            id="home-setup-losing"
            v-model="losing"
            class="setup__input"
            rows="2"
            :placeholder="t('home.setupLosingPlaceholder')"
          />
          <button
            class="setup__btn setup__btn--primary"
            type="button"
            data-setup="save-goals"
            :disabled="saving || goalsToSave.length === 0"
            @click="saveGoals"
          >
            {{ t('home.setupGoalsSave') }}
          </button>
        </template>
      </div>
    </div>

    <!-- 2. A model -->
    <div class="setup__step" :data-done="state.modelConnected" data-step="model">
      <div class="setup__mark" aria-hidden="true">{{ state.modelConnected ? '✓' : '2' }}</div>
      <div class="setup__body">
        <div class="setup__name">{{ t('home.setupModel') }}</div>
        <p class="setup__text">
          {{ state.modelConnected ? t('home.setupModelDone', { provider: settings.aiProvider }) : t('home.setupModelHint') }}
        </p>
        <button
          v-if="!state.modelConnected"
          class="setup__btn setup__btn--primary"
          type="button"
          data-setup="connect-model"
          @click="connectModel"
        >
          {{ t('home.setupModelConnect') }}
        </button>
      </div>
    </div>

    <!-- 3. The agents -->
    <div class="setup__step" :data-done="state.agentsOn" data-step="agents">
      <div class="setup__mark" aria-hidden="true">{{ state.agentsOn ? '✓' : '3' }}</div>
      <div class="setup__body">
        <div class="setup__name">{{ t('home.setupAgents') }}</div>
        <p class="setup__text">{{ state.agentsOn ? t('home.setupAgentsDone') : t('home.scanNoRecipe') }}</p>
        <button
          v-if="!state.agentsOn"
          class="setup__btn setup__btn--primary"
          type="button"
          data-setup="turn-on"
          :disabled="saving"
          @click="turnOnAgents"
        >
          {{ t('home.scanTurnOn') }}
        </button>
      </div>
    </div>

    <!-- Optional: start at login -->
    <div v-if="state.startAtLogin !== null" class="setup__step" :data-done="state.startAtLogin" data-step="login">
      <div class="setup__mark" aria-hidden="true">{{ state.startAtLogin ? '✓' : '·' }}</div>
      <div class="setup__body">
        <label class="setup__toggle">
          <input
            type="checkbox"
            data-setup="login"
            :checked="state.startAtLogin"
            :disabled="saving"
            @change="setStartAtLogin(!state.startAtLogin)"
          />
          {{ t('home.setupLogin') }}
        </label>
        <p class="setup__text">{{ t('home.setupLoginHint') }}</p>
      </div>
    </div>
  </section>
</template>

<style scoped>
.setup {
  margin-top: 18px;
  padding: 14px 16px 6px;
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 10px;
}
.setup__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 12px;
}
.setup__title {
  margin: 0;
  font-size: 14px;
  font-weight: 600;
}
.setup__hide {
  padding: 0;
  border: 0;
  background: none;
  font: inherit;
  font-size: 11px;
  color: var(--text-faint);
  cursor: pointer;
}
.setup__hide:hover {
  text-decoration: underline;
}
.setup__intro {
  margin: 4px 0 10px;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-muted);
}
.setup__step {
  display: flex;
  gap: 12px;
  padding: 10px 0;
  border-top: 1px solid var(--border);
}
.setup__mark {
  flex: 0 0 22px;
  height: 22px;
  border-radius: 50%;
  border: 1px solid var(--border);
  font-size: 11px;
  line-height: 20px;
  text-align: center;
  color: var(--text-muted);
}
.setup__step[data-done='true'] .setup__mark {
  border-color: var(--accent, var(--text-muted));
  color: var(--accent, var(--text));
}
.setup__body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.setup__name {
  font-size: 13px;
  font-weight: 600;
}
.setup__text {
  margin: 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-muted);
}
.setup__label {
  font-size: 12px;
  color: var(--text-muted);
  margin-top: 4px;
}
.setup__input {
  width: 100%;
  box-sizing: border-box;
  padding: 6px 9px;
  font: inherit;
  font-size: 13px;
  color: var(--text);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
  resize: vertical;
}
.setup__btn {
  align-self: flex-start;
  padding: 5px 12px;
  font: inherit;
  font-size: 12px;
  color: var(--text);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
  cursor: pointer;
}
.setup__btn--primary {
  border-color: var(--accent, var(--border));
  color: var(--accent, var(--text));
}
.setup__btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.setup__toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  cursor: pointer;
}
</style>
