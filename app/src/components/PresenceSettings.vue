<script setup lang="ts">
/**
 * Prodigy Brain — Settings → Integrations → "Running in the background".
 *
 * The settings live on the Rust side (`presence.json` in the app's data
 * folder, see presence.rs / presence_tray.rs), so the tray, the close
 * behaviour and the notification loop read the same values this screen
 * shows. Every change is saved and applied at once.
 *
 * Desktop only: on a platform without these commands the section hides
 * itself.
 */
import { onMounted, ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useToastsStore } from '../stores/toasts';
import { useI18n } from '../i18n';

interface PresenceState {
  keep_running: boolean;
  notify: boolean;
  quiet_hours: boolean;
  quiet_from: string;
  quiet_to: string;
  tray_notice_shown: boolean;
  start_at_login: boolean;
}

const { t } = useI18n();
const toasts = useToastsStore();

const state = ref<PresenceState | null>(null);
const saving = ref(false);

onMounted(async () => {
  try {
    state.value = await invoke<PresenceState>('presence_get');
  } catch {
    // Mobile build, or the browser preview: nothing to configure.
    state.value = null;
  }
});

/** Send the whole settings object; the reply is what was actually applied. */
async function save(patch: Partial<PresenceState>, startAtLogin?: boolean) {
  if (!state.value || saving.value) return;
  saving.value = true;
  const { start_at_login: _ignored, ...settings } = { ...state.value, ...patch };
  try {
    state.value = await invoke<PresenceState>('presence_set', {
      settings,
      startAtLogin: startAtLogin ?? null,
    });
  } catch (e) {
    toasts.error(String(e));
    // Show what is really in effect rather than what was asked for.
    try {
      state.value = await invoke<PresenceState>('presence_get');
    } catch {
      /* keep the last known state */
    }
  } finally {
    saving.value = false;
  }
}

function onTime(key: 'quiet_from' | 'quiet_to', value: string) {
  if (/^\d{1,2}:\d{2}$/.test(value)) void save({ [key]: value });
}
</script>

<template>
  <section v-if="state" class="presence">
    <h3 class="presence__heading">{{ t('presence.heading') }}</h3>

    <label class="presence__toggle">
      <input
        type="checkbox"
        :checked="state.keep_running"
        :disabled="saving"
        @change="save({ keep_running: !state.keep_running })"
      />
      {{ t('presence.keepRunning') }}
    </label>
    <p class="presence__hint">{{ t('presence.keepRunningHint') }}</p>

    <label class="presence__toggle">
      <input
        type="checkbox"
        :checked="state.start_at_login"
        :disabled="saving || !state.keep_running"
        @change="save({}, !state.start_at_login)"
      />
      {{ t('presence.startAtLogin') }}
    </label>
    <p class="presence__hint">{{ t('presence.startAtLoginHint') }}</p>

    <label class="presence__toggle">
      <input
        type="checkbox"
        :checked="state.notify"
        :disabled="saving"
        @change="save({ notify: !state.notify })"
      />
      {{ t('presence.notify') }}
    </label>
    <p class="presence__hint">{{ t('presence.notifyHint') }}</p>

    <div v-if="state.notify" class="presence__body">
      <label class="presence__toggle">
        <input
          type="checkbox"
          :checked="state.quiet_hours"
          :disabled="saving"
          @change="save({ quiet_hours: !state.quiet_hours })"
        />
        {{ t('presence.quietHours') }}
      </label>
      <div v-if="state.quiet_hours" class="presence__row">
        <span class="presence__label">{{ t('presence.quietFrom') }}</span>
        <input
          type="time"
          class="presence__input"
          :value="state.quiet_from"
          :disabled="saving"
          @change="onTime('quiet_from', ($event.target as HTMLInputElement).value)"
        />
        <span class="presence__label">{{ t('presence.quietTo') }}</span>
        <input
          type="time"
          class="presence__input"
          :value="state.quiet_to"
          :disabled="saving"
          @change="onTime('quiet_to', ($event.target as HTMLInputElement).value)"
        />
      </div>
      <p class="presence__hint">{{ t('presence.quietHoursHint') }}</p>
    </div>
  </section>
</template>

<style scoped>
.presence {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.presence__heading {
  font-size: 13px;
  font-weight: 600;
  color: var(--text);
  margin: 18px 0 6px;
}
.presence__toggle {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  cursor: pointer;
}
.presence__hint {
  margin: 0;
  font-size: 11px;
  color: var(--text-faint);
  line-height: 1.5;
}
.presence__body {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-top: 4px;
  padding: 10px 12px;
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.presence__row {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  font-size: 12px;
}
.presence__label {
  color: var(--text-muted);
  font-size: 11px;
}
.presence__input {
  font-size: 12px;
  padding: 2px 6px;
  background: var(--bg-elev);
  color: var(--text);
  border: 1px solid var(--border);
  border-radius: 4px;
}
</style>
