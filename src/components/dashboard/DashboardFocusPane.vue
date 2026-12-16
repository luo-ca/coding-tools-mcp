<script setup lang="ts">
import { CheckCircle2, Pin, Plus, Sparkles } from "@lucide/vue";
import BaseButton from "$src/components/ui/BaseButton.vue";
import EmptyState from "$src/components/ui/EmptyState.vue";
import GlassCard from "$src/components/ui/GlassCard.vue";
import StatusPill from "$src/components/ui/StatusPill.vue";
import { statusPresentation } from "$lib/ui-model";
import type { DashboardAttentionItem, DashboardWorkspaceRow } from "$lib/dashboard-types";

defineProps<{
  showFocus: boolean;
  showWorkspaces: boolean;
  focused?: DashboardWorkspaceRow;
  attention: DashboardAttentionItem[];
  attentionTotal: number;
  healthState: string;
  healthLabel: string;
  healthDetail: string;
  spotlightWorkspaces: DashboardWorkspaceRow[];
  totalWorkspaces: number;
  pinnedIds: Set<string>;
  changedCount: (row: DashboardWorkspaceRow) => string | number;
}>();

const emit = defineEmits<{
  "open-path": [target: string | { path: string; query?: Record<string, string> }];
  "open-all-workspaces": [];
  "add-workspace": [];
}>();
</script>

<template>
  <div class="ui-bento-grid ui-bento-grid--compact">
    <!-- Current focus -->
    <GlassCard v-if="showFocus" variant="focal" class="flex flex-col justify-between">
      <div>
        <div class="ui-section-heading">
          <div class="flex items-center gap-2">
            <span class="grid h-6 w-6 place-items-center rounded-[var(--ui-radius-tag)] bg-[var(--ui-accent-soft)] text-[var(--ui-accent)]">
              <Sparkles :size="13" />
            </span>
            <h2>当前焦点</h2>
          </div>
          <StatusPill
            v-if="focused"
            :status="
              focused.query.error || focused.query.stale
                ? 'unknown'
                : (focused.focus.plan?.status ?? focused.focus.goal?.status ?? focused.state?.execution.state ?? 'unknown')
            "
          />
        </div>

        <template v-if="focused">
          <p class="mb-1.5 flex min-w-0 items-center gap-1.5 text-xs text-[var(--ui-text-muted)]">
            <span class="truncate font-medium text-[var(--ui-text-secondary)]">{{ focused.workspace.name }}</span>
            <span aria-hidden="true">·</span>
            <span class="shrink-0">{{ statusPresentation(focused.state?.mode).label }}</span>
          </p>
          <h3 class="ui-focus-title">{{ focused.focus.title }}</h3>
          <p class="ui-secondary line-clamp-2 text-[13px] leading-6">{{ focused.focus.detail }}</p>
          <div v-if="focused.focus.step" class="ui-inset mt-4 flex items-center gap-2 px-3 py-2.5 text-xs text-[var(--ui-text-secondary)]">
            <span class="shrink-0 text-[var(--ui-text-muted)]">当前步骤</span>
            <strong class="min-w-0 truncate font-medium text-[var(--ui-text)]">{{ focused.focus.step.title }}</strong>
          </div>
        </template>
        <div v-else class="ui-empty flex items-start gap-3 p-4">
          <div class="grid h-9 w-9 shrink-0 place-items-center rounded-full bg-[var(--ui-surface)] text-[var(--ui-text-muted)]">
            <Sparkles :size="16" />
          </div>
          <div class="min-w-0">
            <h3>暂无进行中的焦点任务</h3>
            <p>在 AI 会话中发起目标（Goal）或计划（Plan）后，这里会展示当前步骤与进度。</p>
          </div>
        </div>
      </div>

      <div v-if="focused" class="mt-5">
        <div class="flex items-center justify-between text-xs text-[var(--ui-text-muted)]">
          <span>{{ focused.focus.progress.label }}</span>
          <span class="font-mono font-medium text-[var(--ui-text-secondary)]">{{ focused.focus.progress.percent }}%</span>
        </div>
        <div class="ui-progress" :aria-label="focused.focus.progress.label">
          <span :style="{ width: focused.focus.progress.percent + '%' }" />
        </div>
        <div class="ui-actions mt-4">
          <BaseButton size="sm" @click="emit('open-path', `/workspace/${focused.workspace.id}/planning`)">查看任务详情 →</BaseButton>
          <BaseButton size="sm" variant="secondary" @click="emit('open-path', `/workspace/${focused.workspace.id}/changes`)">审查代码变更</BaseButton>
        </div>
      </div>
    </GlassCard>

    <!-- Attention -->
    <GlassCard class="flex flex-col">
      <div class="ui-section-heading">
        <div>
          <h2>待处理</h2>
          <p>阻塞、待验收与连接告警置顶显示。</p>
        </div>
        <span
          class="shrink-0 whitespace-nowrap rounded-[var(--ui-radius-tag)] border px-2 py-0.5 text-[11px] font-semibold tabular-nums"
          :class="
            attentionTotal > 0
              ? 'border-[var(--ui-warning)]/30 bg-[var(--ui-warning-soft)] text-[var(--ui-warning)]'
              : 'border-[var(--ui-success)]/30 bg-[var(--ui-success-soft)] text-[var(--ui-success)]'
          "
        >
          {{ attentionTotal }} 项
        </span>
      </div>

      <div v-if="attentionTotal > 0" class="space-y-0.5">
        <button
          v-if="healthState === 'warning' || healthState === 'error'"
          class="ui-list-action"
          @click="emit('open-path', '/settings/connection?panel=health')"
        >
          <span class="min-w-0">
            <strong>全局连接 · {{ healthLabel }}</strong>
            <small class="truncate">{{ healthDetail }}</small>
          </span>
          <span>排查连接 →</span>
        </button>

        <button
          v-for="item in attention"
          :key="item.key"
          class="ui-list-action"
          @click="emit('open-path', { path: item.path, query: item.query })"
        >
          <span class="min-w-0">
            <strong class="truncate" :title="item.title">{{ item.title }}</strong>
            <small class="truncate">{{ item.detail }}</small>
          </span>
          <span class="shrink-0">{{ item.path.endsWith("/diagnostics") ? "查看诊断" : "前往验收" }} →</span>
        </button>
      </div>

      <div v-else class="ui-inset flex items-center gap-3 p-3.5">
        <div class="grid h-8 w-8 shrink-0 place-items-center rounded-full bg-[var(--ui-success-soft)] text-[var(--ui-success)]">
          <CheckCircle2 :size="16" />
        </div>
        <div class="min-w-0">
          <strong class="block text-[13px] font-medium text-[var(--ui-text)]">没有阻塞或待验收事项</strong>
          <span class="mt-0.5 block text-xs text-[var(--ui-text-muted)]">未打开的工作区按需加载，点「刷新」可同步全部状态。</span>
        </div>
      </div>
    </GlassCard>
  </div>

  <!-- Workspace spotlight -->
  <GlassCard v-if="showWorkspaces">
    <div class="ui-section-heading">
      <div>
        <h2>常用工作区</h2>
        <p>置顶与最近排序的前 {{ spotlightWorkspaces.length }} 个工作区，完整列表在左侧「我的项目」。</p>
      </div>
      <BaseButton v-if="totalWorkspaces > 6" variant="secondary" size="sm" @click="emit('open-all-workspaces')">
        查看全部 {{ totalWorkspaces }} 个 →
      </BaseButton>
      <BaseButton v-else size="sm" @click="emit('add-workspace')">
        <Plus :size="14" /> 添加工作区
      </BaseButton>
    </div>

    <EmptyState v-if="!totalWorkspaces" title="还没有注册任何工作区" description="选择一个本地代码仓库目录，即可通过 MCP 跟踪 AI 修改与任务进度。">
      <BaseButton @click="emit('add-workspace')">添加第一个工作区</BaseButton>
    </EmptyState>

    <div v-else class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
      <button
        v-for="row in spotlightWorkspaces"
        :key="row.workspace.id"
        type="button"
        class="group flex min-w-0 flex-col rounded-[var(--ui-radius-inset)] border border-[var(--ui-line)] bg-[var(--ui-surface)] p-3 text-left transition duration-150 hover:border-[var(--ui-line-strong)] hover:bg-[var(--ui-surface-hover)]"
        @click="emit('open-path', `/workspace/${row.workspace.id}`)"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="inline-flex min-w-0 items-center gap-1.5">
            <Pin v-if="pinnedIds.has(row.workspace.id)" :size="12" class="shrink-0 text-[var(--ui-accent)]" />
            <strong class="truncate text-[13px] font-medium text-[var(--ui-text)] group-hover:text-[var(--ui-accent)]">
              {{ row.workspace.name }}
            </strong>
          </span>
          <span class="shrink-0 font-mono text-[11px] tabular-nums text-[var(--ui-text-muted)]">{{ changedCount(row) }} 变更</span>
        </div>
        <p class="mt-1.5 truncate text-xs text-[var(--ui-text-muted)]">{{ row.focus.title }}</p>
      </button>
    </div>
  </GlassCard>
</template>
