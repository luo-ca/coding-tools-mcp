<script setup lang="ts">
import { FlaskConical, KeyRound, RotateCw, Trash2 } from "@lucide/vue";
import { computed } from "vue";
import BaseButton from "$src/components/ui/BaseButton.vue";
import GlassCard from "$src/components/ui/GlassCard.vue";
import SaveBar from "$src/components/ui/SaveBar.vue";
import SecretField from "$src/components/SecretField.vue";
import SelectField from "$src/components/ui/SelectField.vue";
import StatusPill from "$src/components/ui/StatusPill.vue";
import TextField from "$src/components/ui/TextField.vue";
import ToggleSwitch from "$src/components/ui/ToggleSwitch.vue";
import type {
  CloudflareTokenStatusDto,
  GlobalGatewayConfigDto,
  NamedTunnelTestDto,
} from "$lib/api/global-gateway";
import { isValidHostname, isValidPort } from "$lib/validators";

const props = defineProps<{
  config: GlobalGatewayConfigDto;
  tunnelState: string;
  tunnelLabel?: string;
  tunnelOptions: Array<{ value: string; label: string }>;
  cloudflareModeOptions: Array<{ value: string; label: string }>;
  cloudflareNamedAuthOptions: Array<{ value: string; label: string }>;
  cloudflareHostnameError: string;
  frpOptions: Array<{ value: string; label: string }>;
  tokenStatus: CloudflareTokenStatusDto;
  tokenDraft: string;
  tokenSaving: boolean;
  tokenError: string;
  tunnelTest: NamedTunnelTestDto | null;
  tunnelTesting: boolean;
  tunnelTestError: string;
  canForceRestartCloudflare: boolean;
  tunnelActionError: string;
  dirty: boolean;
  saving: boolean;
  busy: boolean;
  loading: boolean;
  checking: boolean;
  loadError: string;
  error: string;
}>();

const emit = defineEmits<{
  "update-config": [patch: Partial<GlobalGatewayConfigDto>];
  "update-token-draft": [value: string];
  "save-token": [];
  "clear-token": [];
  "test-tunnel": [];
  save: [];
  "restart-cloudflare": [];
}>();

// Named tunnels keep one hostname, so the UI can show the exact Connector URL up front.
const namedEndpoint = computed(() => {
  const host = props.config.cloudflareHostname.trim();
  return props.config.cloudflareMode === "named" && isValidHostname(host) ? `https://${host}/mcp` : "";
});
</script>

<template>
  <GlassCard>
    <div class="section-heading mb-4 flex flex-wrap items-start justify-between gap-3">
      <div>
        <h2 class="text-base font-semibold">公网隧道配置</h2>
        <p class="mt-1 text-xs text-[var(--ui-text-muted)]">所有工作区共享本地端点；FRP 和 Cloudflare 用于提供公网访问。</p>
      </div>
      <StatusPill :status="tunnelState" :label="tunnelLabel" />
    </div>

    <fieldset :disabled="saving || busy || loading || !!loadError" class="grid gap-3">
      <div class="ui-inset p-3">
        <ToggleSwitch
          :model-value="config.enabled"
          label="启用公网连接"
          description="关闭时仍可正常使用本地 MCP 服务，只是不自动暴露公网入口。"
          @update:model-value="emit('update-config', { enabled: $event })"
        />
      </div>
      <div class="settings-two-col">
        <TextField
          :model-value="String(config.localPort)"
          label="MCP 本地端口"
          :error="error && !isValidPort(config.localPort) ? error : undefined"
          type="number"
          @update:model-value="emit('update-config', { localPort: Number($event) })"
        />
        <SelectField
          :model-value="config.tunnelType"
          label="公网方式"
          :options="tunnelOptions"
          @update:model-value="emit('update-config', { tunnelType: $event })"
        />
      </div>

      <template v-if="config.tunnelType === 'frp'">
        <SelectField
          :model-value="config.frpProfileId"
          label="FRP 配置"
          :options="frpOptions"
          @update:model-value="emit('update-config', { frpProfileId: $event })"
        />
        <TextField
          :model-value="config.frpSubdomain"
          label="子域名"
          placeholder="coding-tools"
          @update:model-value="emit('update-config', { frpSubdomain: $event })"
        />
        <template v-if="!config.frpProfileId">
          <div class="settings-two-col">
            <TextField
              :model-value="config.frpServer"
              label="FRP 服务器"
              placeholder="frp.example.com"
              @update:model-value="emit('update-config', { frpServer: $event })"
            />
            <TextField
              :model-value="String(config.frpServerPort)"
              label="端口"
              :error="error && !isValidPort(config.frpServerPort) ? error : undefined"
              type="number"
              @update:model-value="emit('update-config', { frpServerPort: Number($event) })"
            />
          </div>
          <div class="ui-inset p-3">
            <ToggleSwitch
              :model-value="config.frpTls"
              label="启用 FRP TLS 加密传输"
              description="适用于校园网/企业网限制明文 FRP 控制端口的环境。"
              @update:model-value="emit('update-config', { frpTls: $event })"
            />
          </div>
        </template>
      </template>

      <template v-if="config.tunnelType === 'cloudflare'">
        <SelectField
          :model-value="config.cloudflareMode"
          label="Cloudflare 隧道模式"
          :options="cloudflareModeOptions"
          hint="快速隧道免账号但地址随机且会被 Cloudflare 限流；命名隧道用自有域名，地址固定。"
          @update:model-value="emit('update-config', { cloudflareMode: $event })"
        />

        <template v-if="config.cloudflareMode === 'named'">
          <div class="ui-banner text-xs leading-5">
            先在 Cloudflare 仪表盘创建 Tunnel，并把 Public Hostname 指向本机端口 {{ config.localPort }}；应用只负责运行隧道与上报状态。
          </div>
          <TextField
            :model-value="config.cloudflareHostname"
            label="公网主机名"
            placeholder="mcp.example.com"
            :error="cloudflareHostnameError || undefined"
            hint="填域名本身，不要带 https://、端口或路径。命名隧道会用它生成固定公网地址。"
            @update:model-value="emit('update-config', { cloudflareHostname: $event })"
          />
          <p v-if="namedEndpoint" class="break-all text-xs text-[var(--ui-text-muted)]">
            固定公网地址：<code>{{ namedEndpoint }}</code>
          </p>
          <SelectField
            :model-value="config.cloudflareNamedAuth"
            label="凭证方式"
            :options="cloudflareNamedAuthOptions"
            @update:model-value="emit('update-config', { cloudflareNamedAuth: $event })"
          />

          <template v-if="config.cloudflareNamedAuth === 'credentials'">
            <div class="settings-two-col">
              <TextField
                :model-value="config.cloudflareTunnelId"
                label="隧道 ID / 名称"
                placeholder="6f8e5e05-e045-4fdd-8651-b16ab4fd67a8"
                @update:model-value="emit('update-config', { cloudflareTunnelId: $event })"
              />
              <TextField
                :model-value="config.cloudflareCredentialsFile"
                label="凭据文件"
                placeholder="C:\\Users\\you\\.cloudflared\\<tunnel-id>.json"
                @update:model-value="emit('update-config', { cloudflareCredentialsFile: $event })"
              />
            </div>
            <p class="text-xs leading-5 text-[var(--ui-text-muted)]">
              凭据文件由 `cloudflared tunnel login` + `cloudflared tunnel create` 生成，默认在用户目录的 .cloudflared 下；应用会据此生成临时 ingress 配置。
            </p>
          </template>

          <div v-else class="ui-inset p-3">
            <div class="flex flex-wrap items-start justify-between gap-2">
              <div class="min-w-0">
                <strong class="text-xs">隧道 Token</strong>
                <p class="mt-1 break-all text-xs text-[var(--ui-text-muted)]">
                  {{ tokenStatus.hasToken ? `已保存 ${tokenStatus.preview}` : "尚未保存 Token" }}
                  <span v-if="tokenStatus.tunnelId" class="block">隧道：{{ tokenStatus.tunnelId }}</span>
                  <span v-if="tokenStatus.accountId" class="block">账号：{{ tokenStatus.accountId }}</span>
                </p>
              </div>
              <BaseButton
                v-if="tokenStatus.hasToken"
                variant="ghost"
                size="sm"
                :busy="tokenSaving"
                @click="emit('clear-token')"
              >
                <Trash2 v-if="!tokenSaving" :size="13" />清除
              </BaseButton>
            </div>
            <div class="mt-3 flex flex-wrap items-center gap-2">
              <div class="min-w-[220px] flex-1">
                <SecretField
                  :model-value="tokenDraft"
                  :disabled="saving || busy"
                  @update:model-value="emit('update-token-draft', $event)"
                />
              </div>
              <BaseButton
                variant="secondary"
                size="sm"
                :busy="tokenSaving"
                :disabled="saving || busy || !tokenDraft.trim()"
                @click="emit('save-token')"
              >
                <KeyRound v-if="!tokenSaving" :size="13" />保存 Token
              </BaseButton>
            </div>
            <p v-if="tokenError" class="ui-danger mt-2 break-words text-xs" role="alert" aria-live="assertive">{{ tokenError }}</p>
            <p class="mt-2 text-xs leading-5 text-[var(--ui-text-muted)]">Token 只保存在本机后端，界面仅显示指纹，保存时会校验结构（base64 JSON 且含 a/t 字段）。</p>
          </div>

          <div class="tunnel-action-row ui-inset p-3">
            <div class="min-w-0 flex-1">
              <strong class="text-xs">测试命名隧道</strong>
              <p class="mt-1 text-xs leading-5 text-[var(--ui-text-muted)]">
                临时启动一次连接，确认已连上 Cloudflare 边缘且公网 /mcp 可达，完成后自动断开，不影响正在运行的隧道。
              </p>
              <div v-if="tunnelTest" class="mt-2 break-words text-xs leading-5">
                <p :class="tunnelTest.ok ? 'text-[var(--ui-success)]' : 'ui-danger'" class="font-medium">
                  {{ tunnelTest.ok ? "测试通过" : "测试失败" }} · {{ tunnelTest.elapsedMs }} ms
                  <span v-if="tunnelTest.httpStatus">· HTTP {{ tunnelTest.httpStatus }}</span>
                </p>
                <p class="mt-1 text-[var(--ui-text-secondary)]">{{ tunnelTest.detail }}</p>
                <p v-if="tunnelTest.tunnelId" class="mt-1 text-[var(--ui-text-muted)]">隧道：{{ tunnelTest.tunnelId }}</p>
              </div>
              <p v-if="tunnelTestError" class="ui-danger mt-2 break-words text-xs" role="alert" aria-live="assertive">{{ tunnelTestError }}</p>
            </div>
            <BaseButton
              variant="secondary"
              :busy="tunnelTesting"
              :disabled="loading || !!loadError || checking || saving"
              @click="emit('test-tunnel')"
            >
              <FlaskConical v-if="!tunnelTesting" :size="13" />测试连接
            </BaseButton>
          </div>
        </template>

        <template v-else>
          <div class="ui-banner text-xs leading-5">
            Cloudflare Quick Tunnel 会分配临时公网地址；地址变化后，需要把新的 `/mcp` 地址重新填入外部 Connector。
          </div>
          <p class="text-xs leading-5 text-[var(--ui-text-muted)]">
            提示：无账号 Quick Tunnel 有创建频率限制。若日志出现 HTTP 429，说明短时间内重启过多，需要冷却 30–60 分钟，或改用命名隧道。
          </p>
        </template>

        <div class="ui-inset p-3">
          <ToggleSwitch
            :model-value="config.cloudflareHttp2"
            label="使用 HTTP/2 协议（推荐）"
            description="默认开启，通过 HTTP/2 建立隧道以缓解国内网络 QUIC 丢包与 1033/502 断连。"
            @update:model-value="emit('update-config', { cloudflareHttp2: $event })"
          />
        </div>
      </template>

      <div v-if="canForceRestartCloudflare" class="tunnel-action-row ui-inset p-3">
        <div class="min-w-0 flex-1">
          <strong class="text-xs">Cloudflare Tunnel 运维</strong>
          <p class="mt-1 text-xs leading-5 text-[var(--ui-text-muted)]">
            强制终止当前受管理的隧道进程并重新连接（快速隧道会获取新的临时地址），只重启隧道，不会重启本地 MCP 服务。
          </p>
          <p v-if="tunnelActionError" class="ui-danger mt-2 break-words text-xs" role="alert" aria-live="assertive">
            重启失败：{{ tunnelActionError }}
          </p>
        </div>
        <BaseButton
          variant="secondary"
          :busy="busy"
          :disabled="loading || !!loadError || checking"
          aria-label="强制重启 Cloudflare Tunnel"
          @click="emit('restart-cloudflare')"
        >
          <RotateCw v-if="!busy" :size="13" />强制重启隧道
        </BaseButton>
      </div>

      <TextField
        v-if="config.tunnelType === 'none'"
        :model-value="config.publicUrl"
        label="外部公网 URL（可选）"
        placeholder="https://gateway.example.com"
        @update:model-value="emit('update-config', { publicUrl: $event })"
      />

      <div v-if="config.tunnelType !== 'none'" class="ui-inset p-3">
        <ToggleSwitch
          :model-value="config.useProxy"
          label="使用网络代理"
          description="使用网络与工具页的网络代理连接公网隧道。"
          @update:model-value="emit('update-config', { useProxy: $event })"
        />
      </div>

      <SaveBar :dirty="dirty" :busy="saving" :error="error" label="保存连接配置" @save="emit('save')" />
    </fieldset>
  </GlassCard>
</template>

<style scoped>
.section-heading { min-width: 0; }
.tunnel-action-row {
  display: flex;
  align-items: center;
  gap: 12px;
  min-width: 0;
}
.settings-two-col {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: .75rem;
  min-width: 0;
}
@container app-main (max-width: 700px) {
  .settings-two-col { grid-template-columns: 1fr; }
}
@container app-main (max-width: 480px) {
  .tunnel-action-row { align-items: flex-start; flex-wrap: wrap; }
  .tunnel-action-row > button { margin-left: auto; }
}
</style>
