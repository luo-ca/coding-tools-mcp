use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time;

use crate::error::{AppError, AppResult};
use crate::platform::platform;
use crate::tunnel::helpers::{configure_tunnel_command, set_executable_permissions};
use crate::tunnel::process::{
    apply_proxy_env, clear_managed_pid, force_stop_child as force_stop_tunnel_child,
    managed_service_dir, verify_recorded_managed_pid, write_managed_pid,
};
use crate::tunnel::rotate_log_if_needed;

const QUICK_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Named tunnels usually register within seconds but slower routes need headroom.
const NAMED_READY_TIMEOUT: Duration = Duration::from_secs(45);

/// Which cloudflared log line proves the tunnel is usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadySignal {
    /// Quick Tunnel prints its assigned `https://<random>.trycloudflare.com` URL.
    TrycloudflareUrl,
    /// Named Tunnel prints `Registered tunnel connection ...` once an edge accepts it.
    RegisteredConnection,
}

/// Handle to a supervised `cloudflared` child process.
pub struct CloudflareTunnelHandle {
    pub child: Child,
    pub public_url: String,
    pub pid: Option<u32>,
}

pub fn resolve_cloudflared() -> AppResult<PathBuf> {
    platform()
        .cloudflared_candidates()
        .into_iter()
        .find(|path| path.is_file())
        .or_else(|| cached_cloudflared_path().filter(|path| path.is_file()))
        .ok_or_else(|| {
            AppError::Message(
                "未找到 cloudflared。请到「软件管理」安装，或自行安装 Cloudflare Tunnel CLI。\n\
                 Windows 可执行：winget install Cloudflare.cloudflared"
                    .into(),
            )
        })
}

/// Path where the app caches a self-managed cloudflared binary.
pub(crate) fn cached_cloudflared_path() -> Option<PathBuf> {
    platform()
        .app_config_dir()
        .ok()
        .map(|dir| dir.join("bin").join(cloudflared_binary_name()))
}

pub(crate) fn cloudflared_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "cloudflared.exe"
    }
    #[cfg(not(windows))]
    {
        "cloudflared"
    }
}

/// GitHub release asset name for the current platform.
fn cloudflared_release_asset() -> AppResult<&'static str> {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok("cloudflared-windows-amd64.exe")
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        Ok("cloudflared-windows-arm64.exe")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Ok("cloudflared-linux-amd64")
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Ok("cloudflared-linux-arm64")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Ok("cloudflared-darwin-amd64.tgz")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok("cloudflared-darwin-arm64.tgz")
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
    )))]
    {
        Err(AppError::Message(
            "当前平台暂不支持自动下载 cloudflared。".into(),
        ))
    }
}

/// Latest cloudflared release. Pinned for reproducibility; bump as needed.
const CLOUDFLARED_VERSION: &str = "2025.6.1";

/// Download cloudflared into the app cache `bin/` directory, honoring the
/// configured mirror + proxy. Windows/Linux assets are raw binaries; macOS
/// assets are `.tgz` archives that need extraction.
pub(crate) async fn download_cloudflared_to_cache() -> AppResult<PathBuf> {
    let settings = crate::settings::AppSettings::load_or_default();
    let asset = cloudflared_release_asset()?;
    let url = format!(
        "https://github.com/cloudflare/cloudflared/releases/download/{CLOUDFLARED_VERSION}/{asset}"
    );
    let dest =
        cached_cloudflared_path().ok_or_else(|| AppError::Message("无法解析缓存目录。".into()))?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if asset.ends_with(".tgz") {
        let archive_path = dest.with_extension(format!("tgz-{}", uuid::Uuid::new_v4().simple()));
        crate::tunnel::download::download_release_asset_to_file(
            &settings,
            &url,
            "cloudflared",
            &archive_path,
        )
        .await?;
        let archive_for_extract = archive_path.clone();
        let dest_for_extract = dest.clone();
        let extract_result = tokio::task::spawn_blocking(move || {
            let result = extract_cloudflared_from_tar_gz(&archive_for_extract, &dest_for_extract);
            let _ = std::fs::remove_file(&archive_for_extract);
            result
        })
        .await
        .map_err(|err| AppError::Message(format!("解压 cloudflared 任务异常中断: {err}")))?;
        extract_result?;
    } else {
        crate::tunnel::download::download_release_asset_to_file(
            &settings,
            &url,
            "cloudflared",
            &dest,
        )
        .await?;
    }

    set_executable_permissions(&dest, "cloudflared")?;

    if dest.is_file() {
        Ok(dest)
    } else {
        Err(AppError::Message("cloudflared 自动安装失败。".into()))
    }
}

#[cfg(target_os = "macos")]
fn extract_cloudflared_from_tar_gz(archive_path: &Path, dest: &Path) -> AppResult<()> {
    crate::tunnel::helpers::extract_binary_from_tar_gz(archive_path, dest, "cloudflared", |path| {
        path.ends_with("cloudflared")
    })
}

#[cfg(not(target_os = "macos"))]
fn extract_cloudflared_from_tar_gz(_archive_path: &Path, _dest: &Path) -> AppResult<()> {
    Err(AppError::Message(
        "当前平台的 cloudflared 无需解压。".into(),
    ))
}

pub fn extract_trycloudflare_url(line: &str) -> Option<String> {
    const PREFIX: &str = "https://";
    const SUFFIX: &str = ".trycloudflare.com";
    let lower = line.to_ascii_lowercase();
    let mut search_from = 0;

    while let Some(rel) = lower[search_from..].find(PREFIX) {
        let start = search_from + rel;
        let Some(suffix_rel) = lower[start..].find(SUFFIX) else {
            break;
        };
        let end = start + suffix_rel + SUFFIX.len();
        let host = &line[start + PREFIX.len()..end - SUFFIX.len()];
        if host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !host.is_empty() {
            return Some(line[start..end].trim_end_matches('/').to_string());
        }
        search_from = start + PREFIX.len();
    }
    None
}

/// Directory used as cwd and PID storage for managed `cloudflared` processes.
pub(crate) fn managed_cloudflared_dir(scope_id: &str) -> AppResult<PathBuf> {
    managed_service_dir("cloudflared", scope_id, "global-mcp")
}

pub(crate) fn managed_cloudflared_pid_path(scope_id: &str) -> AppResult<PathBuf> {
    Ok(managed_cloudflared_dir(scope_id)?.join("cloudflared.pid"))
}

fn write_managed_cloudflared_pid(scope_id: &str, pid: u32, image_path: &Path) -> AppResult<()> {
    write_managed_pid(&managed_cloudflared_pid_path(scope_id)?, pid, image_path)
}

pub(crate) fn clear_managed_cloudflared_pid(scope_id: &str) {
    if let Ok(path) = managed_cloudflared_pid_path(scope_id) {
        clear_managed_pid(&path);
    }
}

pub(crate) async fn stop_recorded_cloudflared_instance(scope_id: &str) -> AppResult<bool> {
    let path = managed_cloudflared_pid_path(scope_id)?;
    let Some((pid, _recorded_image)) = verify_recorded_managed_pid(&path)? else {
        return Ok(false);
    };

    let _ = platform().terminate_process_tree(pid);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while platform().is_process_alive(pid) && tokio::time::Instant::now() < deadline {
        time::sleep(Duration::from_millis(50)).await;
    }
    clear_managed_pid(&path);
    Ok(true)
}

pub(crate) fn cloudflared_command_args(port: u16, http2: bool) -> Vec<String> {
    let mut args = vec!["tunnel".to_string()];
    if http2 {
        // Prefer HTTP/2 over QUIC to avoid frequent 1033/502 drops on restrictive networks.
        args.push("--protocol".to_string());
        args.push("http2".to_string());
        args.push("--post-quantum=false".to_string());
    }
    args.push("--url".to_string());
    args.push(format!("http://127.0.0.1:{port}"));
    args
}

/// Protocol flags shared by every `cloudflared tunnel` invocation.
fn cloudflared_protocol_args(http2: bool) -> Vec<String> {
    let mut args = vec!["tunnel".to_string()];
    if http2 {
        args.push("--protocol".to_string());
        args.push("http2".to_string());
        args.push("--post-quantum=false".to_string());
    }
    args
}

/// Dashboard-managed named tunnel: all ingress rules come from the token.
/// The token travels through `TUNNEL_TOKEN` so it never shows up in the OS
/// process list (Task Manager / `ps aux`).
pub(crate) fn cloudflared_named_token_args(http2: bool) -> Vec<String> {
    let mut args = cloudflared_protocol_args(http2);
    args.push("run".to_string());
    args
}

/// Environment variable cloudflared reads when `--token` is absent.
pub(crate) const NAMED_TUNNEL_TOKEN_ENV: &str = "TUNNEL_TOKEN";

/// Locally-managed named tunnel: `--config` is a global flag and must precede
/// the `tunnel` subcommand.
pub(crate) fn cloudflared_named_credentials_args(
    config_path: &Path,
    tunnel_id: &str,
    http2: bool,
) -> Vec<String> {
    let mut args = vec![
        "--config".to_string(),
        config_path.to_string_lossy().into_owned(),
    ];
    args.extend(cloudflared_protocol_args(http2));
    args.push("run".to_string());
    args.push(tunnel_id.to_string());
    args
}

fn is_registered_connection_line(line: &str) -> bool {
    line.to_ascii_lowercase()
        .contains("registered tunnel connection")
}

/// Spawn a Cloudflare Quick Tunnel (`cloudflared tunnel [--protocol http2 ...] --url http://127.0.0.1:{port}`).
pub async fn spawn_cloudflare_tunnel(
    port: u16,
    cwd: &Path,
    log_path: &Path,
    use_proxy: bool,
    http2: bool,
) -> AppResult<CloudflareTunnelHandle> {
    spawn_managed_cloudflare(
        cloudflared_command_args(port, http2),
        ReadyRequest::quick(),
        &[],
        &[],
        cwd,
        log_path,
        use_proxy,
        port,
    )
    .await
}

/// Spawn a dashboard-managed named tunnel authenticated by its Token.
///
/// The public hostname lives in the Cloudflare dashboard (Public Hostnames),
/// so the app only needs the Token plus the hostname for URL/auth purposes.
pub async fn spawn_cloudflare_named_token_tunnel(
    token: &str,
    hostname: &str,
    port: u16,
    cwd: &Path,
    log_path: &Path,
    use_proxy: bool,
    http2: bool,
) -> AppResult<CloudflareTunnelHandle> {
    let expected_url = named_tunnel_url(hostname);
    spawn_managed_cloudflare(
        cloudflared_named_token_args(http2),
        ReadyRequest::named(expected_url),
        &[token.to_string()],
        &[(NAMED_TUNNEL_TOKEN_ENV.to_string(), token.to_string())],
        cwd,
        log_path,
        use_proxy,
        port,
    )
    .await
}

/// Spawn a locally-managed named tunnel using a credentials file plus a
/// generated ingress config that points the hostname at the local MCP port.
pub async fn spawn_cloudflare_named_credentials_tunnel(
    config_path: &Path,
    tunnel_id: &str,
    hostname: &str,
    port: u16,
    cwd: &Path,
    log_path: &Path,
    use_proxy: bool,
    http2: bool,
) -> AppResult<CloudflareTunnelHandle> {
    spawn_managed_cloudflare(
        cloudflared_named_credentials_args(config_path, tunnel_id, http2),
        ReadyRequest::named(named_tunnel_url(hostname)),
        &[],
        &[],
        cwd,
        log_path,
        use_proxy,
        port,
    )
    .await
}

pub(crate) fn named_tunnel_url(hostname: &str) -> String {
    format!("https://{}", hostname.trim().trim_end_matches('/'))
}

/// Write the ingress config used by credentials-file mode. The file lives in
/// the managed tunnel directory so deleting it never touches user config.
pub(crate) fn write_named_tunnel_config(
    dir: &Path,
    tunnel_id: &str,
    credentials_file: &Path,
    hostname: &str,
    port: u16,
) -> AppResult<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("config.yml");
    let contents = format!(
        "tunnel: {tunnel_id}\n\
         credentials-file: {credentials}\n\
         no-autoupdate: true\n\
         ingress:\n  \
           - hostname: {hostname}\n    \
             service: http://127.0.0.1:{port}\n  \
           - service: http_status:404\n",
        credentials = yaml_scalar(&credentials_file.to_string_lossy()),
        hostname = hostname.trim(),
    );
    std::fs::write(&path, contents)?;
    Ok(path)
}

/// Quote a scalar so Windows paths (`C:\Users\...`) survive YAML parsing.
fn yaml_scalar(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

struct ReadyRequest {
    signal: ReadySignal,
    timeout: Duration,
    /// URL to report once ready; `None` means "parse it from the log".
    expected_url: Option<String>,
}

impl ReadyRequest {
    fn quick() -> Self {
        Self {
            signal: ReadySignal::TrycloudflareUrl,
            timeout: QUICK_READY_TIMEOUT,
            expected_url: None,
        }
    }

    fn named(expected_url: String) -> Self {
        Self {
            signal: ReadySignal::RegisteredConnection,
            timeout: NAMED_READY_TIMEOUT,
            expected_url: Some(expected_url),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn spawn_managed_cloudflare(
    args: Vec<String>,
    ready: ReadyRequest,
    secrets: &[String],
    envs: &[(String, String)],
    cwd: &Path,
    log_path: &Path,
    use_proxy: bool,
    port: u16,
) -> AppResult<CloudflareTunnelHandle> {
    let is_quick = ready.signal == ReadySignal::TrycloudflareUrl;
    let cloudflared = resolve_cloudflared()?;
    std::fs::create_dir_all(cwd)?;

    let mut cmd = Command::new(&cloudflared);
    cmd.current_dir(cwd);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    configure_tunnel_command(&mut cmd);

    let settings = crate::settings::AppSettings::load_or_default();
    if use_proxy {
        apply_proxy_env(&mut cmd, &settings.proxy);
    }

    cmd.args(&args);
    for (key, value) in envs {
        cmd.env(key, value);
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| AppError::Message(format!("启动 cloudflared 失败: {err}")))?;
    let pid = child.id();
    if let Some(pid) = pid {
        let _ = write_managed_cloudflared_pid("global-mcp", pid, &cloudflared);
    }

    if let Some(parent) = log_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            return Err(cleanup_spawned_child(child, pid, error.into()).await);
        }
    }

    let (ready_tx, ready_rx) = oneshot::channel();
    let log_path = log_path.to_path_buf();
    let log_path_for_error = log_path.clone();
    let signal = ready.signal;
    let expected_url = ready.expected_url.clone();
    let secrets: Vec<String> = secrets.to_vec();

    if let Some(stdout) = child.stdout.take() {
        let stderr = child.stderr.take();
        tokio::spawn(async move {
            stream_cloudflare_output(
                stdout,
                stderr,
                &log_path,
                ready_tx,
                signal,
                expected_url,
                secrets,
            )
            .await;
        });
    } else {
        let _ = ready_tx.send(TunnelReady {
            public_url: None,
            error: Some("cloudflared 未提供可读取的输出流。".into()),
        });
    }

    let ready_result = match time::timeout(ready.timeout, ready_rx).await {
        Err(_) => Err(AppError::Message(if is_quick {
            format!(
                "cloudflared 已启动，但在 {} 秒内没有返回 trycloudflare.com 公网地址。\n\
                 请检查：1) MCP 服务是否已在本机端口 {port} 运行；2) 设置 → 通用 → 网络代理 是否配置为手动代理（如 http://127.0.0.1:7890）；\
                 3) 查看日志 {log_hint}{tail}",
                ready.timeout.as_secs(),
                log_hint = log_path_for_error.display(),
                tail = format_log_tail(&log_path_for_error, 6),
            )
        } else {
            format!(
                "cloudflared 已启动，但在 {} 秒内没有连上 Cloudflare 边缘（未出现 Registered tunnel connection）。\n\
                 请检查：1) 隧道 Token/凭据是否与仪表盘中的隧道一致；2) 仪表盘 Public Hostname 是否已指向本机端口 {port}；\
                 3) 网络代理是否阻断 cloudflared；4) 查看日志 {log_hint}{tail}",
                ready.timeout.as_secs(),
                log_hint = log_path_for_error.display(),
                tail = format_log_tail(&log_path_for_error, 6),
            )
        })),
        Ok(Err(_)) => Err(AppError::Message("cloudflared 输出流意外结束。".into())),
        Ok(Ok(ready)) => Ok(ready),
    };
    let ready = match ready_result {
        Ok(ready) => ready,
        Err(error) => return Err(cleanup_spawned_child(child, pid, error).await),
    };

    if let Some(detail) = ready.error {
        let log_hint = log_path_for_error.clone();
        return Err(cleanup_spawned_child(
            child,
            pid,
            AppError::Message(format!("{detail}\n日志：{}", log_hint.display())),
        )
        .await);
    }

    let Some(public_url) = ready.public_url else {
        let error = AppError::Message(format!(
            "cloudflared 已启动，但没有解析到公网地址。请查看日志：{}",
            log_path_for_error.display()
        ));
        return Err(cleanup_spawned_child(child, pid, error).await);
    };

    Ok(CloudflareTunnelHandle {
        child,
        public_url,
        pid,
    })
}

/// Last `count` log lines, prefixed with a newline, for actionable timeouts.
fn format_log_tail(log_path: &Path, count: usize) -> String {
    let Ok(contents) = std::fs::read_to_string(log_path) else {
        return String::new();
    };
    let lines: Vec<&str> = contents.lines().rev().take(count).collect();
    if lines.is_empty() {
        return String::new();
    }
    let mut tail = String::from("\n最近日志：");
    for line in lines.into_iter().rev() {
        tail.push_str("\n  ");
        tail.push_str(line.trim());
    }
    tail
}

async fn cleanup_spawned_child(child: Child, pid: Option<u32>, start_error: AppError) -> AppError {
    let stop_result = force_stop_tunnel_child(child, pid, "cloudflared").await;
    clear_managed_cloudflared_pid("global-mcp");
    match stop_result {
        Ok(()) => start_error,
        Err(cleanup_error) => AppError::Message(format!(
            "{start_error}; 清理 cloudflared 子进程失败：{cleanup_error}"
        )),
    }
}

struct TunnelReady {
    public_url: Option<String>,
    /// Fatal condition seen in cloudflared output (invalid token, rate limit…).
    error: Option<String>,
}

/// Normalize a cloudflared output line and detect fatal conditions early so the
/// UI reports the real cause instead of a generic 30s timeout.
pub(crate) fn cloudflare_failure_hint(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("failed with status 429") || lower.contains("status 429") {
        return Some(
            "Cloudflare 对无账号 Quick Tunnel 做了频率限制（HTTP 429）：短时间内反复创建隧道会被拒绝，\
             需要冷却 30–60 分钟再试，或改用「命名隧道」绑定自己的域名。"
                .into(),
        );
    }
    if lower.contains("provided tunnel token is not valid") {
        return Some(
            "Cloudflare 判定隧道 Token 无效：请从仪表盘 Tunnel 详情复制完整 Token，或改用本地凭据文件方式。"
                .into(),
        );
    }
    if lower.contains("invalid tunnel secret") {
        return Some(
            "隧道凭据无效（Invalid tunnel secret）：Token/凭据文件与隧道不匹配，可能已在仪表盘重置。"
                .into(),
        );
    }
    if lower.contains("failed to parse quick tunnel credentials") {
        return Some(
            "Cloudflare 返回的 Quick Tunnel 凭据无法解析，通常是网络被拦截、代理干扰或出口 IP 被限制。"
                .into(),
        );
    }
    if lower.contains("you are not authorized to access this tunnel") {
        return Some("当前 Token/凭据无权访问该隧道，请检查账号与隧道归属。".into());
    }
    None
}

/// Remove secrets (tunnel tokens) before persisting cloudflared output.
pub(crate) fn redact_secrets(line: &str, secrets: &[String]) -> String {
    let mut redacted = line.to_string();
    for secret in secrets {
        if secret.len() >= 8 && redacted.contains(secret.as_str()) {
            redacted = redacted.replace(secret.as_str(), "***");
        }
    }
    redacted
}

async fn stream_cloudflare_output<R, E>(
    stdout: R,
    stderr: Option<E>,
    log_path: &Path,
    ready_tx: oneshot::Sender<TunnelReady>,
    signal: ReadySignal,
    expected_url: Option<String>,
    secrets: Vec<String>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    E: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let mut ready_tx = Some(ready_tx);
    let mut public_url: Option<String> = None;
    let mut fatal_error: Option<String> = None;

    rotate_log_if_needed(log_path);
    let mut log = match tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await
    {
        Ok(file) => file,
        Err(_) => {
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(TunnelReady {
                    public_url: None,
                    error: Some("无法写入 cloudflared 日志文件。".into()),
                });
            }
            return;
        }
    };

    // cloudflared logs primarily to stderr; read stdout and stderr concurrently.
    let (line_tx, mut line_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    if let Some(stderr) = stderr {
        let stderr_line_tx = line_tx.clone();
        tokio::spawn(async move {
            let mut stderr = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = stderr.next_line().await {
                if stderr_line_tx.send(line).is_err() {
                    break;
                }
            }
        });
    }

    tokio::spawn(async move {
        let mut stdout = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = stdout.next_line().await {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    while let Some(line) = line_rx.recv().await {
        let line = redact_secrets(&line, &secrets);
        let _ = log.write_all(line.as_bytes()).await;
        let _ = log.write_all(b"\n").await;
        let _ = log.flush().await;

        if public_url.is_none() && fatal_error.is_none() {
            if let Some(hint) = cloudflare_failure_hint(&line) {
                fatal_error = Some(hint);
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(TunnelReady {
                        public_url: None,
                        error: fatal_error.clone(),
                    });
                }
                continue;
            }
            let detected = match signal {
                ReadySignal::TrycloudflareUrl => extract_trycloudflare_url(&line),
                ReadySignal::RegisteredConnection => {
                    if is_registered_connection_line(&line) {
                        expected_url.clone()
                    } else {
                        None
                    }
                }
            };
            if let Some(url) = detected {
                public_url = Some(url.clone());
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(TunnelReady {
                        public_url: Some(url),
                        error: None,
                    });
                }
            }
        }
    }

    if let Some(tx) = ready_tx.take() {
        let _ = tx.send(TunnelReady {
            public_url,
            error: fatal_error,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::extract_trycloudflare_url;

    #[test]
    fn extracts_trycloudflare_url_from_log_line() {
        let line = "INF | https://abc-def.trycloudflare.com is your tunnel URL";
        assert_eq!(
            extract_trycloudflare_url(line).as_deref(),
            Some("https://abc-def.trycloudflare.com")
        );
    }

    #[test]
    fn ignores_invalid_hosts() {
        let line = "https://bad_host.trycloudflare.com";
        assert!(extract_trycloudflare_url(line).is_none());
    }

    #[test]
    fn command_args_include_http2_flags_when_enabled() {
        assert_eq!(
            super::cloudflared_command_args(28765, true),
            vec![
                "tunnel",
                "--protocol",
                "http2",
                "--post-quantum=false",
                "--url",
                "http://127.0.0.1:28765",
            ]
        );
        assert_eq!(
            super::cloudflared_command_args(28765, false),
            vec!["tunnel", "--url", "http://127.0.0.1:28765"]
        );
    }

    #[test]
    fn managed_cloudflared_dir_lives_outside_workspace() {
        let dir = super::managed_cloudflared_dir("global-mcp").expect("dir");
        assert!(dir.is_absolute());
        assert!(dir.ends_with(std::path::Path::new("cloudflared").join("global-mcp")));
    }

    #[tokio::test]
    async fn stream_cloudflare_output_closes_cleanly_when_stderr_is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log_path = dir.path().join("cf.log");
        let (tx, rx) = super::oneshot::channel();
        let stdout = std::io::Cursor::new(b"INF no tunnel url here\n".to_vec());
        let stderr: Option<std::io::Cursor<Vec<u8>>> = None;

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            super::stream_cloudflare_output(
                stdout,
                stderr,
                &log_path,
                tx,
                super::ReadySignal::TrycloudflareUrl,
                None,
                Vec::new(),
            ),
        )
        .await
        .expect("stream must not deadlock when stderr is None");

        let ready = rx.await.expect("ready signal");
        assert!(ready.public_url.is_none());
        assert!(ready.error.is_none());
    }

    #[test]
    fn named_token_args_put_run_after_protocol_flags() {
        assert_eq!(
            super::cloudflared_named_token_args(true),
            vec![
                "tunnel",
                "--protocol",
                "http2",
                "--post-quantum=false",
                "run",
            ]
        );
        assert_eq!(
            super::cloudflared_named_token_args(false),
            vec!["tunnel", "run"]
        );
        // The token must travel via env so it never appears in the process list.
        assert_eq!(super::NAMED_TUNNEL_TOKEN_ENV, "TUNNEL_TOKEN");
        assert!(!super::cloudflared_named_token_args(true)
            .iter()
            .any(|arg| arg == "--token"));
    }

    #[test]
    fn named_credentials_args_keep_config_as_global_flag() {
        let args = super::cloudflared_named_credentials_args(
            std::path::Path::new("C:\\tmp\\config.yml"),
            "6f8e5e05-e045-4fdd-8651-b16ab4fd67a8",
            true,
        );
        assert_eq!(args[0], "--config");
        assert_eq!(args[1], "C:\\tmp\\config.yml");
        assert_eq!(args[2], "tunnel");
        assert_eq!(
            args.last().map(String::as_str),
            Some("6f8e5e05-e045-4fdd-8651-b16ab4fd67a8")
        );
    }

    #[test]
    fn registered_connection_line_is_detected_in_text_and_json_logs() {
        assert!(super::is_registered_connection_line(
            "2026-12-15T17:51:10Z INF Registered tunnel connection connIndex=1 location=lax08"
        ));
        assert!(super::is_registered_connection_line(
            r#"{"message":"Registered tunnel connection","connIndex":3}"#
        ));
        assert!(!super::is_registered_connection_line(
            "INF Starting metrics server on 127.0.0.1:20241/metrics"
        ));
    }

    #[test]
    fn failure_hints_cover_rate_limit_and_bad_token() {
        let rate_limited = super::cloudflare_failure_hint(
            "quick tunnel provisioning failed with status 429: [10000] Tunnelstore request failed",
        )
        .expect("429 hint");
        assert!(rate_limited.contains("429"));
        assert!(rate_limited.contains("命名隧道"));

        let bad_token = super::cloudflare_failure_hint("Provided Tunnel token is not valid.")
            .expect("token hint");
        assert!(bad_token.contains("Token"));

        assert!(super::cloudflare_failure_hint("INF Registered tunnel connection").is_none());
    }

    #[test]
    fn redaction_strips_tunnel_token_from_output() {
        let token = "eyJhIjoiZmFrZS10b2tlbi12YWx1ZSJ9";
        let line = format!("Settings: map[token:{token} url:http://127.0.0.1:28765]");
        let redacted = super::redact_secrets(&line, &[token.to_string()]);
        assert!(!redacted.contains(token));
        assert!(redacted.contains("***"));
        // Short values are never treated as secrets to avoid mangling normal logs.
        assert_eq!(super::redact_secrets("abc", &["abc".to_string()]), "abc");
    }

    #[test]
    fn named_tunnel_url_normalizes_hostname() {
        assert_eq!(
            super::named_tunnel_url(" mcp.example.com/ "),
            "https://mcp.example.com"
        );
    }

    #[test]
    fn named_tunnel_config_quotes_windows_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = super::write_named_tunnel_config(
            dir.path(),
            "6f8e5e05-e045-4fdd-8651-b16ab4fd67a8",
            std::path::Path::new("C:\\Users\\me\\.cloudflared\\creds.json"),
            "mcp.example.com",
            28765,
        )
        .expect("write config");
        let contents = std::fs::read_to_string(path).expect("read config");
        assert!(contents.contains("tunnel: 6f8e5e05"));
        assert!(contents
            .contains("credentials-file: \"C:\\\\Users\\\\me\\\\.cloudflared\\\\creds.json\""));
        assert!(contents.contains("- hostname: mcp.example.com"));
        assert!(contents.contains("service: http://127.0.0.1:28765"));
        assert!(contents.contains("http_status:404"));
    }
}
