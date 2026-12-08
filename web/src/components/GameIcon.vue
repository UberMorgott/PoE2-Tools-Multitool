<script setup lang="ts">
import { ref, watch } from 'vue';

const props = withDefaults(
  defineProps<{
    iconFile?: string | null;
    alt?: string;
    size?: number;
    kind?: 'wand' | 'currency' | 'omen' | 'essence' | 'bone';
  }>(),
  {
    iconFile: null,
    alt: '',
    size: 28,
    kind: 'currency',
  },
);

const failed = ref(false);
watch(
  () => props.iconFile,
  () => {
    failed.value = false;
  },
);
</script>

<template>
  <span
    class="game-icon"
    :style="{ width: `${size}px`, height: `${size}px` }"
    :title="alt"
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

.game-icon img {
  max-width: 100%;
  max-height: 100%;
  object-fit: contain;
  filter: drop-shadow(0 2px 4px rgba(0, 0, 0, 0.75));
}
</style>
