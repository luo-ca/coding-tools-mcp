<script setup lang="ts">
import { computed } from "vue";
import { LoaderCircle } from "@lucide/vue";

const props = withDefaults(
  defineProps<{
    type?: "button" | "submit" | "reset";
    variant?: "primary" | "secondary" | "ghost" | "danger";
    size?: "sm" | "md";
    disabled?: boolean;
    busy?: boolean;
    title?: string;
  }>(),
  {
    type: "button",
    variant: "primary",
    size: "md",
    disabled: false,
    busy: false,
  },
);

defineEmits<{ click: [event: MouseEvent] }>();

const classes = computed(() => {
  const sizes = {
    sm: "h-8 px-3 text-xs font-medium rounded-[var(--ui-radius-control)]",
    md: "h-9 px-3.5 text-[13px] font-medium rounded-[var(--ui-radius-control)]",
  };
  const variants = {
    primary:
      "border border-transparent bg-[var(--ui-solid-accent)] text-[var(--ui-on-accent)] hover:bg-[var(--ui-solid-accent-hover)]",
    secondary:
      "border border-[var(--ui-line)] bg-[var(--ui-surface)] text-[var(--ui-text)] hover:border-[var(--ui-line-strong)] hover:bg-[var(--ui-surface-hover)]",
    ghost:
      "border border-transparent bg-transparent text-[var(--ui-text-secondary)] hover:bg-[var(--ui-surface-hover)] hover:text-[var(--ui-text)]",
    danger:
      "border border-transparent bg-[var(--ui-danger)] text-[var(--ui-on-danger)] hover:brightness-105",
  };
  return [sizes[props.size], variants[props.variant]].join(" ");
});
</script>

<template>
  <button
    :type="type"
    :disabled="disabled || busy"
    :aria-busy="busy"
    :title="title"
    :class="classes"
    class="inline-flex shrink-0 cursor-pointer select-none items-center justify-center gap-1.5 whitespace-nowrap tracking-tight outline-none transition-[background,border-color,color,opacity] duration-150 active:scale-[0.985] focus-visible:ring-2 focus-visible:ring-[var(--ui-accent)]/40 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-45"
    @click="$emit('click', $event)"
  >
    <LoaderCircle v-if="busy" :size="size === 'sm' ? 13 : 15" class="animate-spin" />
    <slot />
  </button>
</template>
