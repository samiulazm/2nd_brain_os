<script setup lang="ts">
/**
 * Prodigy Brain — outside tools: connect an MCP server, see its tools,
 * tick the ones agents may use.
 *
 * A connection is a program on this computer that the app starts. The
 * screen never receives a secret back: it only learns whether one is
 * stored. Which tools are allowed is decided here, by the user, and
 * nowhere else.
 */
import { onMounted, reactive, ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useToastsStore } from '../stores/toasts';
import { useI18n } from '../i18n';
import {
  OUTSIDE_MODES,
  commandLine,
  secretNames,
  splitCommandLine,
  toolId,
  validServerName,
  type OutsideMode,
  type OutsideServer,
  type OutsideUse,
} from '../lib/outside';

defineProps<{ used: OutsideUse[] }>();

const { t } = useI18n();
const toasts = useToastsStore();

const servers = ref<OutsideServer[]>([]);
const busy = ref('');
const adding = ref(false);
const form = reactive({ name: '', command: '', secrets: '' });
const formError = ref('');
// What the user is typing for a secret, by "server/NAME". Cleared on save.
const secretDraft = reactive<Record<string, string>>({});

async function run(key: string, work: () => Promise<OutsideServer[]>, done?: string): Promise<boolean> {
  if (busy.value) return false;
  busy.value = key;
  try {
    servers.value = await work();
    if (done) toasts.success(done);
    return true;
  } catch (e) {
    toasts.error(String(e));
    return false;
  } finally {
    busy.value = '';
  }
}

async function load() {
  try {
    servers.value = await invoke<OutsideServer[]>('outside_tools_list');
  } catch {
    servers.value = []; // a build without outside tools
  }
}

async function save() {
  const name = form.name.trim();
  const parts = splitCommandLine(form.command);
  if (!validServerName(name)) {
    formError.value = t('home.outsideBadName');
    return;
  }
  if (parts.length === 0) {
    formError.value = t('home.outsideBadCommand');
    return;
  }
  formError.value = '';
  const ok = await run(
    'save',
    () =>
      invoke<OutsideServer[]>('outside_tools_save', {
        name,
        command: parts[0],
        args: parts.slice(1),
        secrets: secretNames(form.secrets),
      }),
    t('home.outsideSaved'),
  );
  if (ok) {
    adding.value = false;
    form.name = '';
    form.command = '';
    form.secrets = '';
  }
}

async function connect(server: OutsideServer) {
  const ok = await run('connect:' + server.name, () => invoke<OutsideServer[]>('outside_tools_connect', { name: server.name }));
  if (ok) {
    const now = servers.value.find((s) => s.name === server.name);
    toasts.success(t('home.outsideListed', { n: now?.tools.length ?? 0 }));
  }
}

function remove(server: OutsideServer) {
  return run('remove:' + server.name, () => invoke<OutsideServer[]>('outside_tools_remove', { name: server.name }), t('home.outsideRemoved'));
}

function setMode(server: OutsideServer, mode: string) {
  return run('mode:' + server.name, () => invoke<OutsideServer[]>('outside_tools_set_mode', { name: server.name, mode }));
}

function allow(server: OutsideServer, tool: string, allowed: boolean) {
  return run('allow:' + server.name + tool, () =>
    invoke<OutsideServer[]>('outside_tools_allow', { name: server.name, tool, allowed }),
  );
}

async function saveSecret(server: OutsideServer, name: string) {
  const key = server.name + '/' + name;
  const value = secretDraft[key] ?? '';
  if (!value.trim()) return;
  const ok = await run(
    'secret:' + key,
    () => invoke<OutsideServer[]>('outside_tools_set_secret', { name: server.name, var: name, value }),
    t('home.outsideSecretSaved'),
  );
  if (ok) secretDraft[key] = '';
}

function usedLine(server: OutsideServer, used: OutsideUse[]): string {
  const u = used.find((x) => x.server === server.name);
  return u ? t('home.outsideUsed', { calls: u.calls, runs: u.runs }) : t('home.outsideNotUsed');
}

function modeOf(server: OutsideServer): OutsideMode {
  return OUTSIDE_MODES.includes(server.mode) ? server.mode : 'off';
}

onMounted(() => void load());
</script>

<template>
  <section class="outside" aria-labelledby="outside-heading" data-testid="outside-tools">
    <h2 id="outside-heading" class="outside__h2">{{ t('home.outsideHeading') }}</h2>
    <p class="outside__text">{{ t('home.outsideIntro') }}</p>
    <p v-if="servers.length === 0 && !adding" class="outside__text" data-outside="none">{{ t('home.outsideNone') }}</p>

    <article v-for="server in servers" :key="server.name" class="outside__server" :data-outside-server="server.name">
      <div class="outside__head">
        <span class="outside__name">{{ server.name }}</span>
        <span class="outside__chip" data-outside="state">
          {{ t(server.connected ? 'home.outsideConnected' : 'home.outsideStopped') }}
        </span>
        <span class="outside__meta" data-outside="used">{{ usedLine(server, used) }}</span>
      </div>
      <code class="outside__code" data-outside="command">{{ commandLine(server) }}</code>

      <div v-for="(name, i) in server.secrets" :key="name" class="outside__row" :data-outside-secret="name">
        <span class="outside__meta">
          {{ name }}: {{ t(server.secrets_set[i] ? 'home.outsideSecretSet' : 'home.outsideSecretMissing') }}
        </span>
        <input
          v-model="secretDraft[server.name + '/' + name]"
          class="outside__input outside__input--short"
          type="password"
          autocomplete="off"
          :placeholder="t('home.outsideSecretPlaceholder')"
          :aria-label="name"
        />
        <button
          class="outside__btn"
          type="button"
          :disabled="!!busy || !(secretDraft[server.name + '/' + name] ?? '').trim()"
          @click="saveSecret(server, name)"
        >
          {{ t('home.outsideSecretSave') }}
        </button>
      </div>

      <div class="outside__row">
        <label class="outside__meta" :for="'outside-mode-' + server.name">{{ t('home.outsideModeLabel') }}</label>
        <select
          :id="'outside-mode-' + server.name"
          class="outside__input outside__input--short"
          data-outside="mode"
          :value="modeOf(server)"
          :disabled="!!busy"
          @change="setMode(server, ($event.target as HTMLSelectElement).value)"
        >
          <option v-for="mode in OUTSIDE_MODES" :key="mode" :value="mode">{{ t('home.outsideMode_' + mode) }}</option>
        </select>
      </div>

      <p v-if="server.tools.length === 0" class="outside__text" data-outside="no-tools">{{ t('home.outsideNoTools') }}</p>
      <template v-else>
        <p class="outside__text">{{ t('home.outsideToolsHeading') }}</p>
        <ul class="outside__tools">
          <li v-for="tool in server.tools" :key="tool.name" class="outside__tool" :data-outside-tool="tool.name">
            <label class="outside__tick">
              <input
                type="checkbox"
                :checked="server.allowed.includes(tool.name)"
                :disabled="!!busy"
                @change="allow(server, tool.name, ($event.target as HTMLInputElement).checked)"
              />
              <span class="outside__name outside__name--tool">{{ tool.name }}</span>
            </label>
            <span class="outside__chip" :class="{ 'outside__chip--warn': !tool.read_only }">
              {{ t(tool.read_only ? 'home.outsideReadOnly' : 'home.outsideMayChange') }}
            </span>
            <span class="outside__meta outside__desc">{{ tool.description }}</span>
            <code class="outside__code outside__code--id">{{ toolId(server.name, tool.name) }}</code>
          </li>
        </ul>
      </template>

      <div class="outside__row">
        <button class="outside__btn" type="button" data-outside="connect" :disabled="!!busy" @click="connect(server)">
          {{
            busy === 'connect:' + server.name
              ? t('home.outsideConnecting')
              : t(server.tools.length ? 'home.outsideReconnect' : 'home.outsideConnect')
          }}
        </button>
        <button class="outside__btn" type="button" data-outside="remove" :disabled="!!busy" @click="remove(server)">
          {{ t('home.outsideRemove') }}
        </button>
      </div>
    </article>

    <div v-if="!adding" class="outside__row">
      <button class="outside__btn" type="button" data-outside="add" @click="adding = true">{{ t('home.outsideAdd') }}</button>
    </div>
    <form v-else class="outside__form" data-outside="form" @submit.prevent="save">
      <label class="outside__meta" for="outside-name">{{ t('home.outsideName') }}</label>
      <input id="outside-name" v-model="form.name" class="outside__input" type="text" autocomplete="off" spellcheck="false" data-outside="name" />
      <label class="outside__meta" for="outside-command">{{ t('home.outsideCommand') }}</label>
      <input
        id="outside-command"
        v-model="form.command"
        class="outside__input"
        type="text"
        autocomplete="off"
        spellcheck="false"
        data-outside="command-input"
        :placeholder="t('home.outsideCommandHelp')"
      />
      <label class="outside__meta" for="outside-secrets">{{ t('home.outsideSecrets') }}</label>
      <input id="outside-secrets" v-model="form.secrets" class="outside__input" type="text" autocomplete="off" spellcheck="false" data-outside="secrets-input" />
      <p v-if="formError" class="outside__text" data-outside="form-error">{{ formError }}</p>
      <div class="outside__row">
        <button class="outside__btn outside__btn--primary" type="submit" data-outside="save" :disabled="!!busy">{{ t('home.outsideSave') }}</button>
        <button class="outside__btn" type="button" @click="adding = false; formError = ''">{{ t('home.outsideCancel') }}</button>
      </div>
    </form>
  </section>
</template>

<style scoped>
.outside {
  margin-top: 26px;
}
.outside__h2 {
  font-size: 12px;
  font-weight: 600;
  letter-spacing: 0.04em;
  text-transform: uppercase;
  color: var(--text-muted);
  margin: 0 0 8px;
}
.outside__text {
  font-size: 13px;
  line-height: 1.6;
  color: var(--text-muted);
  margin: 6px 0 0;
}
.outside__server {
  margin-top: 12px;
  padding: 12px 14px;
  border: 1px solid var(--border);
  border-radius: 8px;
}
.outside__head,
.outside__row {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.outside__row {
  margin-top: 10px;
}
.outside__name {
  font-size: 13px;
  font-weight: 600;
}
.outside__name--tool {
  font-weight: 500;
}
.outside__meta {
  font-size: 12px;
  color: var(--text-muted);
}
.outside__chip {
  font-size: 10px;
  padding: 1px 6px;
  border: 1px solid var(--border);
  border-radius: 999px;
  color: var(--text-muted);
}
.outside__chip--warn {
  color: var(--text);
  border-color: var(--text-muted);
}
.outside__code {
  display: block;
  margin-top: 6px;
  font-size: 11px;
  color: var(--text-muted);
  overflow-wrap: anywhere;
}
.outside__code--id {
  flex-basis: 100%;
  margin-top: 0;
  color: var(--text-faint);
}
.outside__tools {
  list-style: none;
  padding: 0;
  margin: 6px 0 0;
}
.outside__tool {
  display: flex;
  align-items: baseline;
  gap: 8px;
  flex-wrap: wrap;
  padding: 6px 0;
  border-bottom: 1px solid var(--border);
}
.outside__tick {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  cursor: pointer;
}
.outside__desc {
  flex: 1 1 240px;
  min-width: 0;
}
.outside__form {
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-top: 12px;
}
.outside__input {
  width: 100%;
  box-sizing: border-box;
  padding: 6px 9px;
  font: inherit;
  font-size: 13px;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.outside__input--short {
  width: auto;
  min-width: 200px;
}
.outside__btn {
  padding: 5px 12px;
  font: inherit;
  font-size: 12px;
  color: var(--text);
  background: var(--bg-elev);
  border: 1px solid var(--border);
  border-radius: 6px;
  cursor: pointer;
}
.outside__btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.outside__btn--primary {
  border-color: var(--accent, var(--border));
  color: var(--accent, var(--text));
}
</style>
