<script setup lang="ts">
import { onMounted, ref, watch } from 'vue';
import type { Release } from '../changelog';

const visible = defineModel<boolean>('visible', { required: true });

const props = withDefaults(
  defineProps<{
    releases: readonly Release[];
    current?: string;
    header?: string;
  }>(),
  {
    current: undefined,
    header: 'История изменений',
  },
);

const emit = defineEmits<{
  (e: 'closed'): void;
}>();

const dialogRef = ref<HTMLDialogElement | null>(null);

function syncOpenState(open: boolean): void {
  const el = dialogRef.value;
  if (!el) return;
  if (open) {
    if (!el.open) el.showModal();
  } else if (el.open) {
    el.close();
  }
}

watch(visible, (next) => {
  syncOpenState(next);
});

onMounted(() => {
  if (visible.value) {
    syncOpenState(true);
  }
});

function closeDialog(): void {
  visible.value = false;
}

function onNativeClose(): void {
  visible.value = false;
  emit('closed');
}

function onBackdropClick(ev: MouseEvent): void {
  if (ev.target === dialogRef.value) {
    closeDialog();
  }
}

function formatDate(iso: string): string {
  const [y, m, d] = iso.split('-').map(Number);
  if (!y || !m || !d) return iso;
  return new Date(y, m - 1, d).toLocaleDateString('ru-RU');
}
</script>

<template>
  <dialog
    ref="dialogRef"
    class="changelog-dialog"
    aria-labelledby="changelog-dialog-title"
    data-testid="changelog-dialog"
    @close="onNativeClose"
    @click="onBackdropClick"
  >
    <div class="changelog-frame">
      <header class="changelog-header">
        <h2 id="changelog-dialog-title">{{ props.header }}</h2>
        <button
          type="button"
          class="changelog-close"
          aria-label="Закрыть"
          @click="closeDialog"
        >
          ✕
        </button>
      </header>

      <div class="changelog-body">
        <section
          v-for="release in props.releases"
          :key="release.version"
          class="changelog-release"
          :class="{ 'changelog-release--current': release.version === props.current }"
          :data-testid="`release-${release.version}`"
        >
          <div class="changelog-release-head">
            <h3 class="mono">v{{ release.version }}</h3>
            <span class="changelog-date">{{ formatDate(release.date) }}</span>
            <span v-if="release.version === props.current" class="badge badge-ok">
              Установлена
            </span>
          </div>
          <ul v-if="release.changes.length" class="changelog-list">
            <li v-for="change in release.changes" :key="change">
              {{ change }}
            </li>
          </ul>
        </section>
      </div>

      <footer class="changelog-footer">
        <button type="button" class="btn btn-sm" autofocus @click="closeDialog">
          Закрыть
        </button>
      </footer>
    </div>
  </dialog>
</template>

<style scoped>
.changelog-dialog {
  padding: 0;
  margin: auto;
  width: min(560px, calc(100vw - 24px));
  max-height: min(82vh, 680px);
  border: 1px solid var(--border-gold);
  background: linear-gradient(180deg, #1b1612 0%, #110e0c 100%);
  color: var(--text-main);
  box-shadow:
    0 18px 48px rgba(0, 0, 0, 0.8),
    0 0 24px rgba(184, 148, 86, 0.14),
    inset 0 1px 0 rgba(228, 197, 128, 0.18);
  overflow: hidden;
}

.changelog-dialog[open] {
  display: flex;
}

.changelog-dialog::backdrop {
  background: rgba(6, 5, 4, 0.76);
  backdrop-filter: blur(2px);
}

.changelog-frame {
  display: flex;
  flex-direction: column;
  width: 100%;
  max-height: min(82vh, 680px);
  min-height: 0;
}

.changelog-header {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 12px 16px;
  border-bottom: 1px solid var(--border-bronze);
  background: linear-gradient(180deg, #211b15 0%, #171310 100%);
}

.changelog-header h2 {
  font-size: 0.98rem;
  text-transform: uppercase;
  letter-spacing: 0.06em;
}

.changelog-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  padding: 0;
  border: 1px solid var(--border-bronze);
  background: var(--bg-input);
  color: var(--text-muted);
  cursor: pointer;
  font-size: 0.85rem;
  line-height: 1;
  transition: color 0.14s ease, border-color 0.14s ease, background 0.14s ease;
}

.changelog-close:hover {
  border-color: var(--border-bright);
  color: var(--text-gold);
  background: rgba(184, 148, 86, 0.14);
}

.changelog-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 14px 16px;
}

.changelog-release {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 11px 13px;
  border: 1px solid var(--border-bronze);
  background: linear-gradient(180deg, rgba(25, 21, 18, 0.95) 0%, rgba(15, 13, 11, 0.95) 100%);
}

.changelog-release--current {
  border-color: var(--border-bright);
  box-shadow:
    inset 0 1px 0 rgba(228, 197, 128, 0.16),
    0 0 12px rgba(184, 148, 86, 0.12);
}

.changelog-release-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.changelog-release-head h3 {
  font-size: 0.92rem;
  color: var(--text-gold);
  letter-spacing: 0.03em;
}

.changelog-date {
  font-size: 0.78rem;
  color: var(--text-muted);
}

.changelog-list {
  margin: 0;
  padding-left: 18px;
  display: flex;
  flex-direction: column;
  gap: 4px;
  font-size: 0.84rem;
  color: var(--text-main);
}

.changelog-list li::marker {
  color: var(--border-gold);
}

.changelog-footer {
  flex-shrink: 0;
  display: flex;
  justify-content: flex-end;
  padding: 10px 16px;
  border-top: 1px solid var(--border-bronze);
  background: rgba(15, 13, 11, 0.9);
}
</style>
