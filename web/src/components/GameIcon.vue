<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue';

const props = withDefaults(
  defineProps<{
    iconFile?: string | null;
    alt?: string;
    size?: number;
    kind?: 'wand' | 'currency' | 'omen' | 'essence' | 'bone';
    tooltipTitle?: string | null;
    tooltipBody?: string | null;
    tooltipPrice?: string | null;
  }>(),
  {
    iconFile: null,
    alt: '',
    size: 28,
    kind: 'currency',
    tooltipTitle: null,
    tooltipBody: null,
    tooltipPrice: null,
  },
);

const failed = ref(false);
const hostRef = ref<HTMLElement | null>(null);
const tipRef = ref<HTMLElement | null>(null);
const visible = ref(false);
const pos = ref({ top: 0, left: 0 });
let listenersBound = false;

const hasRichTooltip = computed(() => Boolean(props.tooltipTitle || props.tooltipBody));

watch(
  () => props.iconFile,
  () => {
    failed.value = false;
  },
);

watch(hasRichTooltip, (active) => {
  if (!active && visible.value) hideTooltip();
});

function positionTooltip(): void {
  const host = hostRef.value;
  if (!host) return;
  const rect = host.getBoundingClientRect();
  const tipRect = tipRef.value?.getBoundingClientRect();
  const tipW = tipRect?.width ?? 290;
  const tipH = tipRect?.height ?? 84;
  const margin = 8;
  const gap = 8;
  const vw = window.innerWidth;
  const vh = window.innerHeight;

  let left = rect.left + rect.width / 2 - tipW / 2;
  left = Math.max(margin, Math.min(left, vw - tipW - margin));

  let top = rect.top - tipH - gap;
  if (top < margin) {
    top = rect.bottom + gap;
  }
  if (top + tipH > vh - margin) {
    top = Math.max(margin, vh - tipH - margin);
  }

  pos.value = { top: Math.round(top), left: Math.round(left) };
}

function hideTooltip(): void {
  visible.value = false;
  unbindDismissListeners();
}

function bindDismissListeners(): void {
  if (listenersBound) return;
  listenersBound = true;
  window.addEventListener('scroll', hideTooltip, { capture: true, passive: true });
  window.addEventListener('wheel', hideTooltip, { capture: true, passive: true });
  window.addEventListener('resize', hideTooltip, { passive: true });
  window.addEventListener('pointerdown', hideTooltip, { capture: true, passive: true });
}

function unbindDismissListeners(): void {
  if (!listenersBound) return;
  listenersBound = false;
  window.removeEventListener('scroll', hideTooltip, true);
  window.removeEventListener('wheel', hideTooltip, true);
  window.removeEventListener('resize', hideTooltip);
  window.removeEventListener('pointerdown', hideTooltip, true);
}

function onEnter(): void {
  if (!hasRichTooltip.value) return;
  visible.value = true;
  positionTooltip();
  bindDismissListeners();
  void nextTick(() => {
    if (visible.value) positionTooltip();
  });
}

onBeforeUnmount(() => {
  unbindDismissListeners();
});
</script>

<template>
  <span
    ref="hostRef"
    class="game-icon"
    :class="{ 'game-icon--tooltip': hasRichTooltip }"
    :style="{ width: `${size}px`, height: `${size}px` }"
    :title="hasRichTooltip ? '' : alt"
    @mouseenter="onEnter"
    @mouseleave="hideTooltip"
  >
    <img
      v-if="iconFile && !failed"
      :src="`/assets/game/icons/${encodeURIComponent(iconFile)}`"
      :alt="alt"
      :width="size"
      :height="size"
      decoding="async"
      @error="failed = true"
    />
    <svg
      v-else
      :width="size"
      :height="size"
      viewBox="0 0 32 32"
      aria-hidden="true"
    >
      <rect
        x="2"
        y="2"
        width="28"
        height="28"
        rx="2"
        fill="#14110e"
        stroke="#6b5435"
        stroke-width="1.5"
      />
      <template v-if="kind === 'wand'">
        <line x1="8" y1="24" x2="23" y2="9" stroke="#c8a464" stroke-width="2.5" stroke-linecap="round" />
        <circle cx="23" cy="9" r="3" fill="#7998f8" stroke="#e4c580" stroke-width="1" />
      </template>
      <template v-else-if="kind === 'omen'">
        <polygon points="16,5 25,16 16,27 7,16" fill="#2c1721" stroke="#c89b5e" stroke-width="1.5" />
        <circle cx="16" cy="16" r="3" fill="#d9534f" />
      </template>
      <template v-else-if="kind === 'essence'">
        <polygon points="16,5 24,13 21,26 11,26 8,13" fill="#172434" stroke="#7998f8" stroke-width="1.5" />
      </template>
      <template v-else-if="kind === 'bone'">
        <circle cx="16" cy="16" r="8" fill="#12271e" stroke="#4fd18b" stroke-width="1.6" />
        <circle cx="16" cy="16" r="3" fill="#4fd18b" />
      </template>
      <template v-else>
        <circle cx="16" cy="16" r="9" fill="#2b2115" stroke="#e4c580" stroke-width="1.5" />
        <circle cx="16" cy="16" r="4" fill="#c8a464" />
      </template>
    </svg>

    <Teleport to="body">
      <div
        v-if="visible && hasRichTooltip"
        ref="tipRef"
        class="game-icon-tooltip"
        role="tooltip"
        :style="{ top: `${pos.top}px`, left: `${pos.left}px` }"
      >
        <div v-if="tooltipTitle || tooltipPrice" class="game-icon-tooltip__head">
          <span v-if="tooltipTitle" class="game-icon-tooltip__title">{{ tooltipTitle }}</span>
          <span v-if="tooltipPrice" class="game-icon-tooltip__price">{{ tooltipPrice }}</span>
        </div>
        <div v-if="tooltipBody" class="game-icon-tooltip__body">{{ tooltipBody }}</div>
      </div>
    </Teleport>
  </span>
</template>

<style scoped>
.game-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  vertical-align: middle;
}

.game-icon--tooltip {
  cursor: help;
}

.game-icon img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  filter: drop-shadow(0 2px 4px rgba(0, 0, 0, 0.75));
}
</style>

<style>
.game-icon-tooltip {
  position: fixed;
  z-index: 9999;
  pointer-events: none;
  max-width: min(340px, calc(100vw - 16px));
  padding: 8px 10px;
  border-radius: 5px;
  background: rgba(14, 12, 10, 0.97);
  border: 1px solid var(--border-gold, #b89456);
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.9), 0 0 12px rgba(200, 164, 100, 0.2);
  color: var(--text-main, #e6dac3);
  font-family: var(--font-ui, 'Segoe UI', system-ui, sans-serif);
  font-size: 12.2px;
  line-height: 1.42;
}

.game-icon-tooltip__head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  padding-bottom: 5px;
  margin-bottom: 5px;
  border-bottom: 1px solid rgba(184, 148, 86, 0.3);
}

.game-icon-tooltip__title {
  font-family: var(--font-display, 'PoE2Display', Georgia, serif);
  font-weight: 600;
  font-size: 12.8px;
  color: var(--text-gold, #e4c580);
  letter-spacing: 0.02em;
}

.game-icon-tooltip__price {
  flex-shrink: 0;
  font-family: var(--font-mono, 'Cascadia Mono', Consolas, monospace);
  font-size: 11.4px;
  color: var(--text-rare, #f0d07c);
  background: rgba(184, 148, 86, 0.14);
  border: 1px solid rgba(184, 148, 86, 0.35);
  border-radius: 3px;
  padding: 1px 5px;
}

.game-icon-tooltip__body {
  white-space: pre-line;
  color: var(--text-main, #e6dac3);
}
</style>
