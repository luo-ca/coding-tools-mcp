import { invoke } from "@tauri-apps/api/core";

export interface GlobalGatewayConfigDto {
  enabled: boolean;
  localPort: number;
  tunnelType: string;
  publicUrl: string;
  cloudflareMode: string;
  cloudflareHostname: string;
  cloudflareNamedAuth: string;
  cloudflareCredentialsFile: string;
  cloudflareTunnelId: string;
  cloudflareHttp2: boolean;
  frpProfileId: string;
  frpServer: string;
  frpSubdomain: string;
  frpServerPort: number;
  frpTls: boolean;
  useProxy: boolean;
}

export interface CloudflareTokenStatusDto {
  hasToken: boolean;
  /** Fingerprint such as `eyJhIj…7a8f`; the token itself stays in the backend. */
  preview: string;
  tunnelId: string;
  accountId: string;
}

export interface NamedTunnelTestDto {
  ok: boolean;
  stage: string;
  detail: string;
  tunnelId: string;
  accountId: string;
  publicUrl: string;
  httpStatus: number | null;
  elapsedMs: number;
}

export interface GlobalGatewayStatusDto {
  state: string;
  localUrl: string;
  publicUrl: string;
  detail: string;
}

export interface GatewayHealthItemDto {
  label: string;
  ok: boolean;
  detail: string;
}

export interface GeminiLocalBridgeStatusDto {
  command: string;
  binaryPath: string;
  binaryReady: boolean;
  authFilePath: string;
  credentialsReady: boolean;
  authType: string;
  endpoint: string;
  issue: string;
}

export const DEFAULT_GLOBAL_GATEWAY: GlobalGatewayConfigDto = {
  enabled: false,
  localPort: 28765,
  tunnelType: "none",
  publicUrl: "",
  cloudflareMode: "quick",
  cloudflareHostname: "",
  cloudflareNamedAuth: "token",
  cloudflareCredentialsFile: "",
  cloudflareTunnelId: "",
  cloudflareHttp2: true,
  frpProfileId: "",
  frpServer: "",
  frpSubdomain: "",
  frpServerPort: 7000,
  frpTls: false,
  useProxy: true,
};

export const getGlobalGatewayConfig = () => invoke<GlobalGatewayConfigDto>("get_global_gateway_config");
export const setGlobalGatewayConfig = (config: GlobalGatewayConfigDto) => invoke<void>("set_global_gateway_config", { config });
export const restartGlobalCloudflareTunnel = () => invoke<GlobalGatewayStatusDto>("restart_global_cloudflare_tunnel");
export const getCloudflareTokenStatus = () => invoke<CloudflareTokenStatusDto>("get_global_cloudflare_token_status");
export const saveCloudflareToken = (token: string) => invoke<CloudflareTokenStatusDto>("save_global_cloudflare_token", { token });
export const clearCloudflareToken = () => invoke<CloudflareTokenStatusDto>("clear_global_cloudflare_token");
export const testCloudflareNamedTunnel = () => invoke<NamedTunnelTestDto>("test_global_cloudflare_named_tunnel");
export const getGlobalGatewayStatus = () => invoke<GlobalGatewayStatusDto>("get_global_gateway_status");
export const checkGlobalGatewayHealth = () => invoke<GatewayHealthItemDto[]>("check_global_gateway_health");
export const getGeminiLocalBridgeStatus = () => invoke<GeminiLocalBridgeStatusDto>("get_gemini_local_bridge_status");
export const prepareGeminiLocalBridge = () => invoke<GeminiLocalBridgeStatusDto>("prepare_gemini_local_bridge");
