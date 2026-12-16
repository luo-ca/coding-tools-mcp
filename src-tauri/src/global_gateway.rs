use std::sync::LazyLock;
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Serialize;
use tokio::process::Child;
use tokio::sync::Mutex;

use crate::data::DataStore;
use crate::error::{AppError, AppResult};
use crate::secret::SecretStore;
use crate::settings::{AppSettings, GlobalGatewayConfig};
use crate::tunnel::{cloudflare, frp};

const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
const OFFLINE_DEBOUNCE_THRESHOLD: u8 = 2;
/// Cloudflare rejects bursts of Quick Tunnel provisioning with HTTP 429; skip
/// further automatic attempts for this long instead of hammering the API.
const QUICK_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(180);

/// App-secret slot that stores the Cloudflare named-tunnel token.
const CLOUDFLARE_TOKEN_SCOPE: &str = "global_gateway";
const CLOUDFLARE_TOKEN_ITEM: &str = "cloudflare_tunnel_token";

#[derive(Debug, Default)]
struct TunnelHealthTracker {
    consecutive_offline: u8,
    was_offline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HealDecision {
    NoOp,
    RestartTunnel,
}

impl TunnelHealthTracker {
    /// Only run the public HTTPS probe when recovering from a debounced outage
    /// while the child process remained alive; in steady online state or when
    /// the child already exited, `evaluate` ignores `public_healthy`.
    fn needs_public_health_probe(&self, child_alive: bool) -> bool {
        child_alive && self.was_offline
    }

    /// Debounce transient network blips: require `OFFLINE_DEBOUNCE_THRESHOLD`
    /// consecutive offline observations before entering outage state, never
    /// kill a live process during an outage (so `loginFailExit = false` can
    /// self-recover), and trigger a heal once connectivity returns if the
    /// child exited or remained unhealthy.
    fn evaluate(
        &mut self,
        child_alive: bool,
        network_online: bool,
        public_healthy: bool,
    ) -> HealDecision {
        if !network_online {
            self.consecutive_offline = self.consecutive_offline.saturating_add(1);
            if self.consecutive_offline >= OFFLINE_DEBOUNCE_THRESHOLD {
                self.was_offline = true;
            }
            return HealDecision::NoOp;
        }

        self.consecutive_offline = 0;
        let recovering = self.was_offline;
        self.was_offline = false;

        if !child_alive {
            return HealDecision::RestartTunnel;
        }
        if recovering && !public_healthy {
            return HealDecision::RestartTunnel;
        }
        HealDecision::NoOp
    }
}

static HEALTH_TRACKER: LazyLock<std::sync::Mutex<TunnelHealthTracker>> =
    LazyLock::new(|| std::sync::Mutex::new(TunnelHealthTracker::default()));

/// Timestamp until which automatic Quick Tunnel attempts are suppressed after a
/// Cloudflare HTTP 429, so a restart loop cannot extend the rate-limit window.
static QUICK_RATE_LIMIT_UNTIL: LazyLock<std::sync::Mutex<Option<Instant>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

fn quick_rate_limit_remaining() -> Option<Duration> {
    let guard = QUICK_RATE_LIMIT_UNTIL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    guard.and_then(|until| until.checked_duration_since(Instant::now()))
}

fn note_quick_rate_limited() {
    let mut guard = QUICK_RATE_LIMIT_UNTIL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *guard = Some(Instant::now() + QUICK_RATE_LIMIT_COOLDOWN);
}

fn clear_quick_rate_limit() {
    let mut guard = QUICK_RATE_LIMIT_UNTIL
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    *guard = None;
}

/// Cloudflare answers Quick Tunnel provisioning bursts with HTTP 429.
fn is_quick_rate_limited(error: &AppError) -> bool {
    let message = error.to_string();
    message.contains("429") || message.contains("频率限制")
}

fn is_quick_tunnel(config: &GlobalGatewayConfig) -> bool {
    config.tunnel_type == "cloudflare" && config.cloudflare_mode != "named"
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalGatewayStatusDto {
    pub state: String,
    pub local_url: String,
    pub public_url: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayHealthItem {
    pub label: String,
    pub ok: bool,
    pub detail: String,
}

enum TunnelChild {
    Cloudflare { child: Child, pid: Option<u32> },
    Frp { child: Child, pid: Option<u32> },
}

struct GatewayRuntime {
    config: GlobalGatewayConfig,
    public_url: String,
    tunnel: Option<TunnelChild>,
}

static RUNTIME: LazyLock<Mutex<Option<GatewayRuntime>>> = LazyLock::new(|| Mutex::new(None));
static PROBE_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .expect("probe client")
});
static HEALTH_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(HEALTH_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(2)
        .build()
        .expect("health client")
});

/// Start only the public transport for the single Global MCP endpoint.
///
/// Cloudflare/FRP point directly at the one Global MCP local port; workspace
/// selection happens inside the MCP session rather than in the public URL.
pub async fn ensure_started() -> AppResult<GlobalGatewayStatusDto> {
    let settings = AppSettings::load_or_default();
    let config = settings.global_gateway.clone();
    if !config.enabled {
        return Err(AppError::Message("全局 MCP 公网入口尚未启用。".into()));
    }

    let mut guard = RUNTIME.lock().await;
    if let Some(runtime) = guard.as_mut() {
        let tunnel_alive = match runtime.tunnel.as_mut() {
            Some(TunnelChild::Cloudflare { child, .. } | TunnelChild::Frp { child, .. }) => {
                matches!(child.try_wait(), Ok(None))
            }
            None => true,
        };
        if tunnel_alive && runtime.config == config {
            crate::port_tunnel::observe_base(if settings.global_mcp_auth_type == "noauth" {
                ""
            } else {
                &runtime.public_url
            });
            return Ok(status_from_runtime(runtime));
        }
    }
    if let Some(runtime) = guard.take() {
        stop_runtime(runtime, false).await?;
    }

    crate::port_tunnel::observe_base("");
    if is_quick_tunnel(&config) {
        if let Some(remaining) = quick_rate_limit_remaining() {
            return Err(AppError::Message(format!(
                "Cloudflare 仍在限制 Quick Tunnel 创建（HTTP 429），约 {} 秒后才会解除。\n\
                 可稍后点击「强制重启隧道」，或在「公网隧道配置」中改用命名隧道绑定自己的域名。",
                remaining.as_secs()
            )));
        }
    }
    let tunnel_result = start_tunnel(&config, &settings).await;
    let (public_url, tunnel) = match tunnel_result {
        Ok(value) => {
            if is_quick_tunnel(&config) {
                clear_quick_rate_limit();
            }
            value
        }
        Err(error) => {
            if is_quick_tunnel(&config) && is_quick_rate_limited(&error) {
                note_quick_rate_limited();
            }
            return Err(error);
        }
    };

    let mut effective_config = config.clone();
    if !public_url.is_empty() && effective_config.public_url != public_url {
        effective_config.public_url = public_url.clone();
        let resolved = public_url.clone();
        DataStore::update_file(|data| {
            data.global_gateway.public_url = resolved;
            Ok(())
        })?;
    }

    let runtime = GatewayRuntime {
        config: effective_config,
        public_url,
        tunnel,
    };
    let status = status_from_runtime(&runtime);
    crate::port_tunnel::observe_base(if settings.global_mcp_auth_type == "noauth" {
        ""
    } else {
        &runtime.public_url
    });
    *guard = Some(runtime);
    Ok(status)
}

/// Force-restart the managed Cloudflare tunnel (quick or named) without
/// touching the MCP runtime.
pub async fn force_restart_cloudflare_tunnel() -> AppResult<GlobalGatewayStatusDto> {
    let settings = AppSettings::load_or_default();
    let config = settings.global_gateway.clone();
    validate_cloudflare_restart(&config)?;

    crate::port_tunnel::observe_base("");
    let mut guard = RUNTIME.lock().await;
    if let Some(runtime) = guard.take() {
        stop_runtime(runtime, true).await?;
    }

    // Explicit user action: allow one attempt even during a quick-tunnel cooldown.
    let (public_url, tunnel) = match start_tunnel(&config, &settings).await {
        Ok(value) => {
            if is_quick_tunnel(&config) {
                clear_quick_rate_limit();
            }
            value
        }
        Err(error) => {
            if is_quick_tunnel(&config) && is_quick_rate_limited(&error) {
                note_quick_rate_limited();
            }
            return Err(error);
        }
    };
    if public_url.trim().is_empty() {
        let error = "Cloudflare Quick Tunnel 启动后没有返回公网 URL。";
        if let Some(tunnel) = tunnel {
            if let Err(cleanup_error) = stop_tunnel_child(tunnel, true).await {
                return Err(AppError::Message(format!(
                    "{error} 停止新 Tunnel 也失败：{cleanup_error}"
                )));
            }
        }
        return Err(AppError::Message(error.into()));
    }

    let mut effective_config = config.clone();
    effective_config.public_url = public_url.clone();
    let resolved = public_url.clone();
    if let Err(error) = DataStore::update_file(|data| {
        data.global_gateway.public_url = resolved;
        Ok(())
    }) {
        if let Some(tunnel) = tunnel {
            if let Err(cleanup_error) = stop_tunnel_child(tunnel, true).await {
                return Err(AppError::Message(format!(
                    "保存 Cloudflare Quick URL 失败：{error}；停止新 Tunnel 也失败：{cleanup_error}"
                )));
            }
        }
        return Err(error);
    }

    let runtime = GatewayRuntime {
        config: effective_config,
        public_url,
        tunnel,
    };
    let status = status_from_runtime(&runtime);
    crate::port_tunnel::observe_base(if settings.global_mcp_auth_type == "noauth" {
        ""
    } else {
        &runtime.public_url
    });
    *guard = Some(runtime);
    Ok(status)
}

fn validate_cloudflare_restart(config: &GlobalGatewayConfig) -> AppResult<()> {
    if !config.enabled {
        return Err(AppError::Message("请先启用全局 MCP 公网连接。".into()));
    }
    if config.tunnel_type != "cloudflare" {
        return Err(AppError::Message(
            "强制重启仅适用于 Cloudflare Tunnel。".into(),
        ));
    }
    if !is_quick_tunnel(config) {
        validate_cloudflare_named_fields(config)?;
    }
    Ok(())
}

pub async fn stop() -> AppResult<()> {
    let mut guard = RUNTIME.lock().await;
    crate::port_tunnel::observe_base("");
    if let Some(runtime) = guard.take() {
        stop_runtime(runtime, false).await?;
    }
    Ok(())
}

/// Synchronous last-resort cleanup invoked from Tauri exit hooks when Tokio may
/// already be shutting down. Prevents orphaned `frpc` / `cloudflared` processes.
pub fn terminate_children_sync() {
    if let Ok(mut guard) = RUNTIME.try_lock() {
        if let Some(mut runtime) = guard.take() {
            if let Some(tunnel) = runtime.tunnel.take() {
                match tunnel {
                    TunnelChild::Cloudflare { mut child, pid } => {
                        if let Some(pid) = pid {
                            let _ = crate::platform::platform().terminate_process_tree(pid);
                        }
                        let _ = child.start_kill();
                        cloudflare::clear_managed_cloudflared_pid("global-mcp");
                    }
                    TunnelChild::Frp { mut child, pid } => {
                        if let Some(pid) = pid {
                            let _ = crate::platform::platform().terminate_process_tree(pid);
                        }
                        let _ = child.start_kill();
                        frp::clear_managed_frpc_pid("global-mcp");
                    }
                }
            }
        }
    }
}

/// Clean up any tunnel child left behind by a previous abnormal exit.
pub async fn cleanup_orphaned_tunnels_on_startup() {
    let _ = frp::stop_recorded_frpc_instance("global-mcp").await;
    let _ = cloudflare::stop_recorded_cloudflared_instance("global-mcp").await;
}

/// Periodic self-healing check for the managed global tunnel (especially FRP
/// overnight router outages). Never kills a live tunnel while the host is offline.
pub async fn heal_tunnel_if_needed() {
    let (config, child_alive, public_url) = {
        let mut guard = RUNTIME.lock().await;
        let Some(runtime) = guard.as_mut() else {
            return;
        };
        if !runtime.config.enabled || runtime.config.tunnel_type != "frp" {
            return;
        }
        let child_alive = match runtime.tunnel.as_mut() {
            Some(TunnelChild::Frp { child, .. }) => child.try_wait().ok().flatten().is_none(),
            _ => false,
        };
        (
            runtime.config.clone(),
            child_alive,
            runtime.public_url.clone(),
        )
    };

    let settings = AppSettings::load_or_default();
    let frp_cfg = frp::global_frp_server_config(&config, &settings, None);
    let network_online =
        probe_frp_server_reachable(&frp_cfg.server_addr, frp_cfg.server_port).await;
    let needs_public_probe = HEALTH_TRACKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .needs_public_health_probe(child_alive);
    let public_healthy = if network_online && needs_public_probe && !public_url.trim().is_empty() {
        check_url(&HEALTH_CLIENT, &public_mcp_url(&public_url))
            .await
            .0
    } else {
        true
    };

    let decision = HEALTH_TRACKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .evaluate(child_alive, network_online, public_healthy);
    if decision != HealDecision::RestartTunnel {
        return;
    }

    let mut guard = RUNTIME.lock().await;
    let Some(runtime) = guard.as_ref() else {
        return;
    };
    if runtime.config != config {
        return;
    }
    if let Some(old_runtime) = guard.take() {
        let _ = stop_runtime(old_runtime, false).await;
    }
    match start_tunnel(&config, &settings).await {
        Ok((next_url, tunnel)) => {
            *guard = Some(GatewayRuntime {
                config,
                public_url: next_url,
                tunnel,
            });
            eprintln!("[global-gateway] auto-healed FRP tunnel after outage/exit");
        }
        Err(error) => {
            eprintln!("[global-gateway] FRP auto-heal failed (will retry): {error}");
            *guard = Some(GatewayRuntime {
                config,
                public_url,
                tunnel: None,
            });
        }
    }
}

async fn probe_frp_server_reachable(server_addr: &str, server_port: u16) -> bool {
    let host = server_addr.trim();
    if host.is_empty() || server_port == 0 {
        return false;
    }
    let target = format!("{host}:{server_port}");
    matches!(
        tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::TcpStream::connect(&target)
        )
        .await,
        Ok(Ok(_))
    )
}

pub async fn status() -> GlobalGatewayStatusDto {
    {
        let guard = RUNTIME.lock().await;
        if let Some(runtime) = guard.as_ref() {
            return status_from_runtime(runtime);
        }
    }
    let settings = AppSettings::load_or_default();
    GlobalGatewayStatusDto {
        state: "stopped".into(),
        local_url: local_mcp_url(settings.global_gateway.local_port),
        public_url: resolved_public_url(&settings.global_gateway),
        detail: if settings.global_gateway.enabled {
            "公网入口已配置，当前未运行".into()
        } else {
            "公网入口未启用；本地 Global MCP 可独立运行".into()
        },
    }
}

pub async fn health() -> Vec<GatewayHealthItem> {
    let settings = AppSettings::load_or_default();
    let status = status().await;
    let client = &*HEALTH_CLIENT;
    let public_fut = async {
        if !settings.global_gateway.enabled {
            (true, "公网入口未启用（仅本地模式）".into())
        } else if status.public_url.trim().is_empty() {
            (false, "公网 URL 未配置或尚未获取".into())
        } else {
            let url = public_mcp_url(&status.public_url);
            check_url(client, &url).await
        }
    };
    let (local, public) = tokio::join!(check_url(client, &status.local_url), public_fut);
    vec![
        GatewayHealthItem {
            label: "Global MCP 本地入口".into(),
            ok: local.0,
            detail: local.1,
        },
        GatewayHealthItem {
            label: "Global MCP 公网入口".into(),
            ok: public.0,
            detail: public.1,
        },
    ]
}

async fn check_url(client: &reqwest::Client, url: &str) -> (bool, String) {
    match client.get(url).send().await {
        Ok(response) => {
            let status = response.status();
            (
                status.is_success(),
                format!("HTTP {} · {url}", status.as_u16()),
            )
        }
        Err(error) => (false, error.to_string()),
    }
}

fn status_from_runtime(runtime: &GatewayRuntime) -> GlobalGatewayStatusDto {
    GlobalGatewayStatusDto {
        state: "running".into(),
        local_url: local_mcp_url(runtime.config.local_port),
        public_url: runtime.public_url.clone(),
        detail: format!(
            "{} · 直接连接唯一 Global MCP Endpoint",
            runtime.config.tunnel_type
        ),
    }
}

async fn stop_runtime(mut runtime: GatewayRuntime, confirm_cloudflare_stop: bool) -> AppResult<()> {
    if let Some(tunnel) = runtime.tunnel.take() {
        stop_tunnel_child(tunnel, confirm_cloudflare_stop).await?;
    }
    Ok(())
}

async fn stop_tunnel_child(tunnel: TunnelChild, confirm_cloudflare_stop: bool) -> AppResult<()> {
    match tunnel {
        TunnelChild::Cloudflare { child, pid } => {
            let result = if confirm_cloudflare_stop {
                crate::tunnel::process::force_stop_child(child, pid, "cloudflared").await
            } else {
                let _ = crate::tunnel::process::stop_child(child, pid).await;
                Ok(())
            };
            cloudflare::clear_managed_cloudflared_pid("global-mcp");
            result?;
        }
        TunnelChild::Frp { child, pid } => {
            let _ = crate::tunnel::process::stop_child(child, pid).await;
            frp::clear_managed_frpc_pid("global-mcp");
        }
    }
    Ok(())
}

async fn start_tunnel(
    config: &GlobalGatewayConfig,
    settings: &AppSettings,
) -> AppResult<(String, Option<TunnelChild>)> {
    match config.tunnel_type.as_str() {
        "" | "none" => Ok((config.public_url.trim_end_matches('/').to_string(), None)),
        "cloudflare" => {
            if config.cloudflare_mode == "named" {
                return start_cloudflare_named(config, settings).await;
            }
            let _ = cloudflare::stop_recorded_cloudflared_instance("global-mcp").await;
            let cwd = cloudflare::managed_cloudflared_dir("global-mcp")?;
            std::fs::create_dir_all(&cwd)?;
            let log = crate::platform::platform()
                .app_config_dir()?
                .join("global-mcp-cloudflared.log");
            let handle = cloudflare::spawn_cloudflare_tunnel(
                config.local_port,
                &cwd,
                &log,
                config.use_proxy,
                config.cloudflare_http2,
            )
            .await?;
            let public_url = handle.public_url.clone();
            Ok((
                public_url,
                Some(TunnelChild::Cloudflare {
                    child: handle.child,
                    pid: handle.pid,
                }),
            ))
        }
        "frp" => {
            let _operation_lock = frp::acquire_frpc_operation_lock("global-mcp").await?;
            let _ = frp::stop_recorded_frpc_instance("global-mcp").await?;
            if config.frp_subdomain.trim().is_empty() {
                return Err(AppError::Message("Global MCP FRP 子域名不能为空。".into()));
            }
            let handle = frp::spawn_global_frpc(config, settings).await?;
            let public_url = frp::frp_public_url(config, settings);
            Ok((
                public_url,
                Some(TunnelChild::Frp {
                    child: handle.child,
                    pid: handle.pid,
                }),
            ))
        }
        other => Err(AppError::Message(format!(
            "不支持的 Global MCP tunnel_type: {other}"
        ))),
    }
}

/// Public URL implied by the configuration, even before the tunnel is running.
///
/// Named tunnels have a stable hostname, so the reported URL (and therefore the
/// OAuth issuer) never falls back to a stale quick-tunnel address.
pub(crate) fn resolved_public_url(config: &GlobalGatewayConfig) -> String {
    if config.tunnel_type == "cloudflare"
        && config.cloudflare_mode == "named"
        && !config.cloudflare_hostname.trim().is_empty()
    {
        return cloudflare::named_tunnel_url(&config.cloudflare_hostname);
    }
    config.public_url.trim_end_matches('/').to_string()
}

pub(crate) fn validate_cloudflare_hostname(hostname: &str) -> AppResult<()> {
    let host = hostname.trim();
    if host.is_empty() {
        return Err(AppError::Message(
            "命名隧道需要填写公网主机名，例如 mcp.example.com。".into(),
        ));
    }
    if host.contains("://") || host.contains('/') || host.contains(':') || host.contains(' ') {
        return Err(AppError::Message(
            "公网主机名只能是域名本身（如 mcp.example.com），不要带 https://、端口或路径。".into(),
        ));
    }
    if host.len() > 253 || !host.contains('.') {
        return Err(AppError::Message(
            "公网主机名不是合法域名：至少包含一个点，且总长度不超过 253。".into(),
        ));
    }
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    };
    if !host.split('.').all(label_ok) {
        return Err(AppError::Message(
            "公网主机名包含非法字符：只允许字母、数字、连字符与点，且每段不超过 63 字符。".into(),
        ));
    }
    Ok(())
}

/// Tunnel credentials embedded in a Cloudflare tunnel Token (base64 JSON).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudflareTokenClaims {
    pub tunnel_id: String,
    pub account_id: String,
}

fn decode_cloudflare_token(token: &str) -> Option<CloudflareTokenClaims> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let engines = [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ];
    for engine in engines {
        let Ok(bytes) = engine.decode(token) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        let tunnel_id = value
            .get("t")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let account_id = value
            .get("a")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        if tunnel_id.is_empty() || account_id.is_empty() {
            return None;
        }
        return Some(CloudflareTokenClaims {
            tunnel_id,
            account_id,
        });
    }
    None
}

/// Validate the Token structure locally so a bad paste fails immediately
/// instead of after a 45s cloudflared timeout.
pub(crate) fn validate_cloudflare_token(token: &str) -> AppResult<CloudflareTokenClaims> {
    if token.trim().is_empty() {
        return Err(AppError::Message("隧道 Token 不能为空。".into()));
    }
    decode_cloudflare_token(token).ok_or_else(|| {
        AppError::Message(
            "Token 格式不正确：应为 Cloudflare 仪表盘「Tunnel → 配置」给出的整段 base64 JSON（含 a/t 字段）。"
                .into(),
        )
    })
}

pub(crate) fn load_cloudflare_named_token() -> AppResult<Option<String>> {
    Ok(
        SecretStore::get_app(CLOUDFLARE_TOKEN_SCOPE, CLOUDFLARE_TOKEN_ITEM)?
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
    )
}

pub(crate) fn save_cloudflare_named_token(token: &str) -> AppResult<CloudflareTokenClaims> {
    let claims = validate_cloudflare_token(token)?;
    SecretStore::set_app(CLOUDFLARE_TOKEN_SCOPE, CLOUDFLARE_TOKEN_ITEM, token.trim())?;
    Ok(claims)
}

pub(crate) fn clear_cloudflare_named_token() -> AppResult<()> {
    SecretStore::remove_app(CLOUDFLARE_TOKEN_SCOPE, CLOUDFLARE_TOKEN_ITEM)
}

/// Never echo a tunnel token back to the UI; show a short fingerprint instead.
pub(crate) fn mask_cloudflare_token(token: &str) -> String {
    let token = token.trim();
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "已保存".into();
    }
    let head: String = chars.iter().take(6).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}…{tail}")
}

pub(crate) fn validate_cloudflare_named_fields(config: &GlobalGatewayConfig) -> AppResult<()> {
    validate_cloudflare_hostname(&config.cloudflare_hostname)?;
    match config.cloudflare_named_auth.trim() {
        "credentials" => {
            if config.cloudflare_tunnel_id.trim().is_empty() {
                return Err(AppError::Message(
                    "本地凭据模式需要填写隧道 ID 或名称（cloudflared tunnel list 中的 UUID/名称）。".into(),
                ));
            }
            let path = config.cloudflare_credentials_file.trim();
            if path.is_empty() {
                return Err(AppError::Message(
                    "本地凭据模式需要填写凭据文件路径，例如 C:\\\\Users\\\\you\\\\.cloudflared\\\\<tunnel-id>.json。"
                        .into(),
                ));
            }
            if !std::path::Path::new(path).is_file() {
                return Err(AppError::Message(format!("找不到隧道凭据文件：{path}")));
            }
        }
        "token" => {}
        other => {
            return Err(AppError::Message(format!(
                "不支持的命名隧道凭证方式：{other}（应为 token 或 credentials）"
            )))
        }
    }
    Ok(())
}

pub(crate) fn validate_cloudflare_named_config(config: &GlobalGatewayConfig) -> AppResult<()> {
    validate_cloudflare_named_fields(config)?;
    if config.cloudflare_named_auth.trim() == "token" {
        let token = load_cloudflare_named_token()?.ok_or_else(|| {
            AppError::Message(
                "尚未保存隧道 Token：请粘贴 Token 后点击「保存 Token」，再启动或测试隧道。".into(),
            )
        })?;
        validate_cloudflare_token(&token)?;
    }
    Ok(())
}

async fn start_cloudflare_named(
    config: &GlobalGatewayConfig,
    _settings: &AppSettings,
) -> AppResult<(String, Option<TunnelChild>)> {
    validate_cloudflare_named_config(config)?;
    let _ = cloudflare::stop_recorded_cloudflared_instance("global-mcp").await;
    let cwd = cloudflare::managed_cloudflared_dir("global-mcp")?;
    std::fs::create_dir_all(&cwd)?;
    let log = crate::platform::platform()
        .app_config_dir()?
        .join("global-mcp-cloudflared.log");
    let hostname = config.cloudflare_hostname.trim();

    let handle = if config.cloudflare_named_auth.trim() == "credentials" {
        let config_path = cloudflare::write_named_tunnel_config(
            &cwd,
            config.cloudflare_tunnel_id.trim(),
            std::path::Path::new(config.cloudflare_credentials_file.trim()),
            hostname,
            config.local_port,
        )?;
        cloudflare::spawn_cloudflare_named_credentials_tunnel(
            &config_path,
            config.cloudflare_tunnel_id.trim(),
            hostname,
            config.local_port,
            &cwd,
            &log,
            config.use_proxy,
            config.cloudflare_http2,
        )
        .await?
    } else {
        let token = load_cloudflare_named_token()?.ok_or_else(|| {
            AppError::Message(
                "尚未保存隧道 Token：请粘贴 Token 后点击「保存 Token」，再启动隧道。".into(),
            )
        })?;
        cloudflare::spawn_cloudflare_named_token_tunnel(
            &token,
            hostname,
            config.local_port,
            &cwd,
            &log,
            config.use_proxy,
            config.cloudflare_http2,
        )
        .await?
    };

    let public_url = handle.public_url.clone();
    Ok((
        public_url,
        Some(TunnelChild::Cloudflare {
            child: handle.child,
            pid: handle.pid,
        }),
    ))
}

/// Result of a one-shot named-tunnel self-test.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedTunnelTestDto {
    pub ok: bool,
    /// spawn | register | reachability
    pub stage: String,
    pub detail: String,
    pub tunnel_id: String,
    pub account_id: String,
    pub public_url: String,
    pub http_status: Option<u16>,
    pub elapsed_ms: u64,
}

/// Connect the configured named tunnel once, wait for edge registration, probe
/// the public `/mcp` endpoint and tear the extra connector down again.
pub async fn test_cloudflare_named_tunnel() -> AppResult<NamedTunnelTestDto> {
    let settings = AppSettings::load_or_default();
    let config = settings.global_gateway.clone();
    if config.tunnel_type != "cloudflare" {
        return Err(AppError::Message(
            "请先把「公网方式」设为 Cloudflare Tunnel。".into(),
        ));
    }
    if config.cloudflare_mode != "named" {
        return Err(AppError::Message(
            "测试仅适用于命名隧道：请先把隧道模式切换为「命名隧道（自有域名）」。".into(),
        ));
    }
    validate_cloudflare_named_config(&config)?;

    let claims = if config.cloudflare_named_auth.trim() == "credentials" {
        CloudflareTokenClaims {
            tunnel_id: config.cloudflare_tunnel_id.trim().to_string(),
            account_id: String::new(),
        }
    } else {
        load_cloudflare_named_token()?
            .as_deref()
            .and_then(|token| validate_cloudflare_token(token).ok())
            .unwrap_or_default()
    };
    let public_url = cloudflare::named_tunnel_url(&config.cloudflare_hostname);
    let started = Instant::now();

    // Never kill or duplicate a live managed tunnel: reuse it for the probe,
    // and refuse cross-config tests instead of clobbering someone else's run.
    let live_hostname = {
        let mut guard = RUNTIME.lock().await;
        guard.as_mut().and_then(|runtime| {
            let alive = match runtime.tunnel.as_mut() {
                Some(TunnelChild::Cloudflare { child, .. }) => matches!(child.try_wait(), Ok(None)),
                _ => false,
            };
            alive.then(|| {
                if runtime.config.cloudflare_mode == "named" {
                    runtime.config.cloudflare_hostname.trim().to_string()
                } else {
                    "Cloudflare Quick Tunnel".to_string()
                }
            })
        })
    };
    if let Some(hostname) = live_hostname {
        if hostname != config.cloudflare_hostname.trim() {
            return Err(AppError::Message(format!(
                "当前已有隧道在运行（{hostname}），请先停止 MCP 服务再测试其他隧道，避免中断现有连接。"
            )));
        }
        let probe = PROBE_CLIENT.get(public_mcp_url(&public_url)).send().await;
        let (http_status, detail) = match probe {
            Ok(response) => {
                let status = response.status().as_u16();
                (
                    Some(status),
                    format!("隧道已在运行，公网端点返回 HTTP {status}（401/403 属于认证正常拦截）。"),
                )
            }
            Err(error) => (
                None,
                format!("隧道进程在运行，但公网端点不可达：{error}。请检查 Public Hostname、DNS 与 MCP 服务状态。"),
            ),
        };
        return Ok(NamedTunnelTestDto {
            ok: http_status.is_some(),
            stage: "reuse".into(),
            detail,
            tunnel_id: claims.tunnel_id,
            account_id: claims.account_id,
            public_url,
            http_status,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
    }

    let tunnel = match start_tunnel(&config, &settings).await {
        Ok((_, tunnel)) => tunnel,
        Err(error) => {
            return Ok(NamedTunnelTestDto {
                ok: false,
                stage: "start".into(),
                detail: error.to_string(),
                tunnel_id: claims.tunnel_id,
                account_id: claims.account_id,
                public_url,
                http_status: None,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
        }
    };
    let registered_ms = started.elapsed().as_millis() as u64;

    let probe = PROBE_CLIENT.get(public_mcp_url(&public_url)).send().await;
    if let Some(tunnel) = tunnel {
        let _ = stop_tunnel_child(tunnel, true).await;
    }

    let (http_status, reachable_detail) = match probe {
        Ok(response) => {
            let status = response.status().as_u16();
            (Some(status), format!("公网端点返回 HTTP {status}"))
        }
        Err(error) => (None, error.to_string()),
    };
    let ok = http_status.is_some();
    let detail = if ok {
        format!(
            "隧道已连上 Cloudflare 边缘（{registered_ms} ms），{}。401/403 属于认证正常拦截，说明链路可达。",
            reachable_detail
        )
    } else {
        format!(
            "隧道进程已连上边缘，但公网端点不可达（{reachable_detail}）。请检查仪表盘 Public Hostname 是否指向本机端口 {}、DNS 是否已指向该隧道、MCP 服务是否在运行。",
            config.local_port
        )
    };

    Ok(NamedTunnelTestDto {
        ok,
        stage: "reachability".into(),
        detail,
        tunnel_id: claims.tunnel_id,
        account_id: claims.account_id,
        public_url,
        http_status,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn local_mcp_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

fn public_mcp_url(public_url: &str) -> String {
    format!("{}/mcp", public_url.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quick_tunnel_config() -> GlobalGatewayConfig {
        GlobalGatewayConfig {
            enabled: true,
            tunnel_type: "cloudflare".into(),
            cloudflare_mode: "quick".into(),
            ..GlobalGatewayConfig::default()
        }
    }

    #[test]
    fn gateway_urls_point_directly_to_single_mcp_endpoint() {
        assert_eq!(local_mcp_url(28765), "http://127.0.0.1:28765/mcp");
        assert_eq!(
            public_mcp_url("https://example.com/"),
            "https://example.com/mcp"
        );
    }

    #[test]
    fn force_restart_requires_cloudflare_tunnel_config() {
        assert!(validate_cloudflare_restart(&quick_tunnel_config()).is_ok());

        let mut disabled = quick_tunnel_config();
        disabled.enabled = false;
        assert!(validate_cloudflare_restart(&disabled).is_err());

        let mut frp = quick_tunnel_config();
        frp.tunnel_type = "frp".into();
        assert!(validate_cloudflare_restart(&frp).is_err());

        // Named tunnels are restarted too, but need a hostname first.
        let mut named = quick_tunnel_config();
        named.cloudflare_mode = "named".into();
        assert!(validate_cloudflare_restart(&named).is_err());
        named.cloudflare_hostname = "mcp.example.com".into();
        assert!(validate_cloudflare_restart(&named).is_ok());
    }

    #[test]
    fn named_hostname_validation_rejects_urls_and_bad_labels() {
        assert!(validate_cloudflare_hostname("mcp.example.com").is_ok());
        assert!(validate_cloudflare_hostname(" a-b.c-d.xyz ").is_ok());
        assert!(validate_cloudflare_hostname("https://mcp.example.com").is_err());
        assert!(validate_cloudflare_hostname("mcp.example.com:8443").is_err());
        assert!(validate_cloudflare_hostname("mcp").is_err());
        assert!(validate_cloudflare_hostname("-bad.example.com").is_err());
        assert!(validate_cloudflare_hostname("mcp example.com").is_err());
        assert!(validate_cloudflare_hostname("").is_err());
    }

    #[test]
    fn tunnel_token_claims_are_parsed_and_masked() {
        let payload = r#"{"a":"597cee9462d93854a2059c9cd07932e1","t":"6f8e5e05-e045-4fdd-8651-b16ab4fd67a8","s":"secret"}"#;
        let token = base64::engine::general_purpose::STANDARD.encode(payload);
        let claims = validate_cloudflare_token(&token).expect("valid token");
        assert_eq!(claims.tunnel_id, "6f8e5e05-e045-4fdd-8651-b16ab4fd67a8");
        assert_eq!(claims.account_id, "597cee9462d93854a2059c9cd07932e1");

        let masked = mask_cloudflare_token(&token);
        assert!(masked.contains('…'));
        assert!(!masked.contains("secret"));
        assert!(masked.len() < token.len());

        assert!(validate_cloudflare_token("not-a-token").is_err());
        assert!(validate_cloudflare_token("   ").is_err());
    }

    #[test]
    fn named_public_url_is_stable_and_quick_url_is_untouched() {
        let mut named = quick_tunnel_config();
        named.cloudflare_mode = "named".into();
        named.cloudflare_hostname = "mcp.example.com".into();
        named.public_url = "https://stale.trycloudflare.com".into();
        assert_eq!(resolved_public_url(&named), "https://mcp.example.com");

        let mut quick = quick_tunnel_config();
        quick.public_url = "https://abc.trycloudflare.com/".into();
        assert_eq!(resolved_public_url(&quick), "https://abc.trycloudflare.com");
    }

    #[test]
    fn quick_rate_limit_flags_only_429_errors() {
        assert!(is_quick_rate_limited(&AppError::Message(
            "quick tunnel provisioning failed with status 429".into()
        )));
        assert!(is_quick_rate_limited(&AppError::Message(
            "Cloudflare 频率限制".into()
        )));
        assert!(!is_quick_rate_limited(&AppError::Message(
            "Provided Tunnel token is not valid.".into()
        )));
        assert!(is_quick_tunnel(&quick_tunnel_config()));
        let mut named = quick_tunnel_config();
        named.cloudflare_mode = "named".into();
        assert!(!is_quick_tunnel(&named));
    }

    #[test]
    fn health_tracker_debounces_outages_and_heals_on_recovery() {
        let mut tracker = TunnelHealthTracker::default();
        assert!(!tracker.needs_public_health_probe(true));
        assert!(!tracker.needs_public_health_probe(false));
        // Single transient blip does not trigger restart or mark prolonged outage.
        assert_eq!(tracker.evaluate(true, false, false), HealDecision::NoOp);
        assert!(!tracker.needs_public_health_probe(true));
        assert_eq!(tracker.evaluate(true, true, false), HealDecision::NoOp);

        // Two consecutive offline checks enter outage, never killing live process.
        assert_eq!(tracker.evaluate(true, false, false), HealDecision::NoOp);
        assert_eq!(tracker.evaluate(true, false, false), HealDecision::NoOp);
        assert!(tracker.needs_public_health_probe(true));
        assert!(!tracker.needs_public_health_probe(false));
        // Once back online, unhealthy live process heals once; healthy process does not thrash.
        assert_eq!(
            tracker.evaluate(true, true, false),
            HealDecision::RestartTunnel
        );
        assert!(!tracker.needs_public_health_probe(true));
        assert_eq!(tracker.evaluate(true, true, true), HealDecision::NoOp);

        // Dead child while online immediately triggers recovery.
        assert_eq!(
            tracker.evaluate(false, true, false),
            HealDecision::RestartTunnel
        );
        // Dead child while offline waits until network returns.
        assert_eq!(tracker.evaluate(false, false, false), HealDecision::NoOp);
    }
}
