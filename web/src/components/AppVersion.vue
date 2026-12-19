<script setup lang="ts">
import { computed, ref } from 'vue';
import { changelog } from '../changelog';
import ChangelogDialog from './ChangelogDialog.vue';

const props = defineProps<{
  version: string;
  updateAvailable?: boolean;
  latestVersion?: string | null;
}>();

const displayVersion = computed(() => {
  const clean = props.version.trim().replace(/^v/i, '');
  return clean.split('-')[0] || '';
});

const label = computed(() => {
  if (!displayVersion.value) return '';
  if (props.updateAvailable) {
    const next = props.latestVersion?.trim();
    return next
      ? `Версия v${displayVersion.value} — доступно обновление ${next} (история изменений)`
      : `Версия v${displayVersion.value} — доступно обновление (история изменений)`;
  }
  return `Версия v${displayVersion.value} — история изменений`;
});

const open = ref(false);
const triggerRef = ref<HTMLButtonElement | null>(null);

function restoreFocus(): void {
  triggerRef.value?.focus();
}
</script>

<template>
  <button
    v-if="displayVersion"
    ref="triggerRef"
    type="button"
    class="app-version mono"
    :class="{ 'app-version--update': props.updateAvailable }"
    aria-haspopup="dialog"
    :aria-label="label"
    :title="label"
    data-testid="app-version"
    @click="open = true"
  >
    <span>v{{ displayVersion }}</span>
    <span v-if="props.updateAvailable" class="app-version-dot" aria-hidden="true" />
  </button>

  <ChangelogDialog
    v-model:visible="open"
    :releases="changelog"
    :current="displayVersion"
    @closed="restoreFocus"
  />
</template>

<style scoped>
.app-version {
  flex: none;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 1px 6px;
  font-size: 0.72rem;
  line-height: 1.3;
  color: var(--text-muted);
  background: var(--bg-input);
  border: 1px solid var(--border-bronze);
  cursor: pointer;
  white-space: nowrap;
  transition: color 0.14s ease, border-color 0.14s ease, background 0.14s ease;
}

.app-version:hover {
  border-color: var(--border-gold);
  background: rgba(184, 148, 86, 0.12);
  color: var(--text-gold);
}

.app-version--update {
  border-color: var(--border-gold);
  color: var(--text-gold);
}

.app-version-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--border-bright);
  box-shadow: 0 0 6px rgba(228, 197, 128, 0.75);
  flex-shrink: 0;
}
</style>
