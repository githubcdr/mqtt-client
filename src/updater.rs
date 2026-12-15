//! Cross-platform self-updater using GitHub Releases.
//!
//! Uses the project's existing pure-Rust TLS stack (`tokio` + `tokio-rustls` +
//! `rustls-rustcrypto`) so all 6 desktop targets (Linux/macOS/Windows on
//! amd64 & arm64) compile with zero C or OpenSSL dependencies.

use rustls::pki_types::ServerName;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/githubcdr/mqtt-client/releases/latest";
const MAX_REDIRECTS: usize = 8;
/// Safety cap on a single HTTP response body so a misbehaving server cannot
/// grow the updater's memory without bound.
const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub tag_name: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: String,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub relaunch_path: PathBuf,
    pub is_macos_bundle: bool,
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    CheckComplete(Result<Option<UpdateInfo>, String>),
    DownloadProgress { downloaded: u64, total: Option<u64> },
    Installing,
    InstallComplete(Result<InstallOutcome, String>),
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Expected GitHub Release asset name for the current OS & CPU architecture.
pub fn platform_asset_name() -> Option<&'static str> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("mqtt-client-linux-amd64.tar.gz")
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some("mqtt-client-linux-arm64.tar.gz")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("mqtt-client-macos-amd64.tar.gz")
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("mqtt-client-macos-arm64.tar.gz")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some("mqtt-client-windows-amd64.exe")
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        Some("mqtt-client-windows-arm64.exe")
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
    )))]
    {
        None
    }
}

/// Parse a semantic version string such as `"v0.4.1"` or `"0.5.0-beta.1"` into `(major, minor, patch)`.
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Best-effort cleanup of leftover `.old` files/bundles from a previous self-update.
pub fn cleanup_old_artifacts() {
    if let Ok(exe) = std::env::current_exe() {
        let old_exe = append_suffix(&exe, ".old");
        let _ = std::fs::remove_file(&old_exe);

        #[cfg(target_os = "macos")]
        if let Some(bundle) = macos_app_bundle_root(&exe) {
            let old_bundle = append_suffix(&bundle, ".old");
            if old_bundle.exists() {
                let _ = std::fs::remove_dir_all(&old_bundle);
            }
        }
    }
}

/// Spawn a background thread that checks GitHub Releases once for a newer version.
pub fn spawn_update_check(tx: mpsc::UnboundedSender<UpdateEvent>) {
    std::thread::Builder::new()
        .name("mqtt-update-check".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(UpdateEvent::CheckComplete(Err(format!(
                        "Failed to start update runtime: {}",
                        e
                    ))));
                    return;
                }
            };

            let result = rt.block_on(check_latest_release());
            let _ = tx.send(UpdateEvent::CheckComplete(result));
        })
        .ok();
}

/// Spawn a background thread that downloads and installs the given release.
pub fn spawn_update_install(info: UpdateInfo, tx: mpsc::UnboundedSender<UpdateEvent>) {
    std::thread::Builder::new()
        .name("mqtt-update-install".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(UpdateEvent::InstallComplete(Err(format!(
                        "Failed to start update runtime: {}",
                        e
                    ))));
                    return;
                }
            };

            let result = rt.block_on(download_and_install(info, &tx));
            let _ = tx.send(UpdateEvent::InstallComplete(result));
        })
        .ok();
}

/// Relaunch the newly installed application and exit the current process.
pub fn relaunch_and_exit(outcome: &InstallOutcome) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if outcome.is_macos_bundle {
            std::process::Command::new("open")
                .arg("-n")
                .arg(&outcome.relaunch_path)
                .spawn()
                .map_err(|e| format!("Failed to relaunch app bundle: {}", e))?;
            std::process::exit(0);
        }
    }

    std::process::Command::new(&outcome.relaunch_path)
        .spawn()
        .map_err(|e| format!("Failed to relaunch updated binary: {}", e))?;
    std::process::exit(0);
}

async fn check_latest_release() -> Result<Option<UpdateInfo>, String> {
    let body = tokio::time::timeout(
        Duration::from_secs(15),
        https_get(LATEST_RELEASE_URL, |_, _| {}),
    )
    .await
    .map_err(|_| "Update check timed out.".to_string())??;

    let release: GithubRelease = serde_json::from_slice(&body)
        .map_err(|e| format!("Failed to parse GitHub release metadata: {}", e))?;

    if release.draft || release.prerelease {
        return Ok(None);
    }

    if !is_newer_version(CURRENT_VERSION, &release.tag_name) {
        return Ok(None);
    }

    let expected_asset = platform_asset_name();
    let matched_asset = expected_asset.and_then(|name| {
        release
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
    });

    let release_name = release
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| release.tag_name.clone());
    let release_notes = release
        .body
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "No release notes provided.".to_string());
    let published_at = release
        .published_at
        .as_deref()
        .and_then(|s| s.split('T').next())
        .unwrap_or("")
        .to_string();

    Ok(Some(UpdateInfo {
        tag_name: release.tag_name,
        name: release_name,
        body: release_notes,
        html_url: release.html_url,
        published_at,
        asset_name: matched_asset.map(|a| a.name.clone()),
        download_url: matched_asset.map(|a| a.browser_download_url.clone()),
        asset_size: matched_asset.and_then(|a| a.size),
    }))
}

async fn download_and_install(
    info: UpdateInfo,
    tx: &mpsc::UnboundedSender<UpdateEvent>,
) -> Result<InstallOutcome, String> {
    let url = info.download_url.as_deref().ok_or_else(|| {
        format!(
            "No downloadable release asset found for this platform. Please download manually from {}",
            info.html_url
        )
    })?;

    let expected_total = info.asset_size;
    let payload = tokio::time::timeout(
        Duration::from_secs(180),
        https_get(url, |downloaded, total| {
            let _ = tx.send(UpdateEvent::DownloadProgress {
                downloaded,
                total: total.or(expected_total),
            });
        }),
    )
    .await
    .map_err(|_| "Update download timed out.".to_string())??;

    if payload.is_empty() {
        return Err("Downloaded update archive was empty.".to_string());
    }

    let _ = tx.send(UpdateEvent::Installing);
    install_downloaded_payload(&payload)
}

#[cfg(target_os = "windows")]
fn install_downloaded_payload(exe_bytes: &[u8]) -> Result<InstallOutcome, String> {
    let current_exe =
        std::env::current_exe().map_err(|e| format!("Could not locate current executable: {}", e))?;
    let parent = current_exe
        .parent()
        .ok_or_else(|| "Executable has no parent directory.".to_string())?;

    let staged = parent.join("mqtt-client.update.tmp.exe");
    std::fs::write(&staged, exe_bytes).map_err(|e| {
        format!(
            "Could not write update to {}: {}",
            staged.display(),
            e
        )
    })?;

    let old_exe = append_suffix(&current_exe, ".old");
    let _ = std::fs::remove_file(&old_exe);

    // Windows allows renaming a running executable, then moving the replacement into place.
    std::fs::rename(&current_exe, &old_exe).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        format!(
            "Could not replace current executable (try running from a writable folder): {}",
            e
        )
    })?;

    if let Err(e) = std::fs::rename(&staged, &current_exe) {
        let _ = std::fs::rename(&old_exe, &current_exe);
        let _ = std::fs::remove_file(&staged);
        return Err(format!("Failed to finalize updated executable: {}", e));
    }

    Ok(InstallOutcome {
        relaunch_path: current_exe,
        is_macos_bundle: false,
    })
}

#[cfg(unix)]
fn install_downloaded_payload(targz_bytes: &[u8]) -> Result<InstallOutcome, String> {
    use std::os::unix::fs::PermissionsExt;

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Could not locate current executable: {}", e))?;

    #[cfg(target_os = "macos")]
    let macos_bundle = macos_app_bundle_root(&current_exe);
    #[cfg(not(target_os = "macos"))]
    let macos_bundle: Option<PathBuf> = None;

    let staging_parent = if let Some(ref bundle) = macos_bundle {
        bundle
            .parent()
            .ok_or_else(|| "App bundle has no parent directory.".to_string())?
            .to_path_buf()
    } else {
        current_exe
            .parent()
            .ok_or_else(|| "Executable has no parent directory.".to_string())?
            .to_path_buf()
    };

    let staging_dir = staging_parent.join(format!(".mqtt-client-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging_dir);
    std::fs::create_dir_all(&staging_dir).map_err(|e| {
        format!(
            "Cannot write to {} (check permissions): {}",
            staging_parent.display(),
            e
        )
    })?;

    let extract_res = (|| -> Result<(), String> {
        let gz = flate2::read::GzDecoder::new(targz_bytes);
        let mut archive = tar::Archive::new(gz);
        archive
            .unpack(&staging_dir)
            .map_err(|e| format!("Failed to extract update archive: {}", e))?;
        Ok(())
    })();

    if let Err(e) = extract_res {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(e);
    }

    #[cfg(target_os = "macos")]
    if let Some(bundle_path) = macos_bundle {
        let new_bundle = find_app_bundle(&staging_dir).ok_or_else(|| {
            let _ = std::fs::remove_dir_all(&staging_dir);
            "Update archive did not contain a macOS .app bundle.".to_string()
        })?;

        // Best-effort clear quarantine attribute if set.
        let _ = std::process::Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&new_bundle)
            .status();

        let old_bundle = append_suffix(&bundle_path, ".old");
        let _ = std::fs::remove_dir_all(&old_bundle);

        std::fs::rename(&bundle_path, &old_bundle).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging_dir);
            format!(
                "Could not replace {}: {}",
                bundle_path.display(),
                e
            )
        })?;

        if let Err(e) = std::fs::rename(&new_bundle, &bundle_path) {
            let _ = std::fs::rename(&old_bundle, &bundle_path);
            let _ = std::fs::remove_dir_all(&staging_dir);
            return Err(format!("Failed to install updated app bundle: {}", e));
        }

        let _ = std::fs::remove_dir_all(&old_bundle);
        let _ = std::fs::remove_dir_all(&staging_dir);

        return Ok(InstallOutcome {
            relaunch_path: bundle_path,
            is_macos_bundle: true,
        });
    }

    // Standalone binary replacement (Linux, or non-bundled macOS binary).
    let staged_bin = find_binary_in_dir(&staging_dir, "mqtt-client").ok_or_else(|| {
        let _ = std::fs::remove_dir_all(&staging_dir);
        "Update archive did not contain the 'mqtt-client' executable.".to_string()
    })?;

    if let Ok(meta) = std::fs::metadata(&staged_bin) {
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        let _ = std::fs::set_permissions(&staged_bin, perms);
    }

    // Atomic rename on Unix replaces the directory entry while the old inode stays mapped.
    if let Err(e) = std::fs::rename(&staged_bin, &current_exe) {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(format!(
            "Could not replace {} (check write permissions): {}",
            current_exe.display(),
            e
        ));
    }

    let _ = std::fs::remove_dir_all(&staging_dir);

    Ok(InstallOutcome {
        relaunch_path: current_exe,
        is_macos_bundle: false,
    })
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg(target_os = "macos")]
fn macos_app_bundle_root(exe: &Path) -> Option<PathBuf> {
    // Expected layout: <Parent>/<Name>.app/Contents/MacOS/<binary>
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension()? == "app" {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn find_app_bundle(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.extension().and_then(|e| e.to_str()) == Some("app") {
            return Some(path);
        }
    }
    None
}

#[cfg(unix)]
fn find_binary_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_binary_in_dir(&path, name) {
                return Some(found);
            }
        }
    }
    None
}

// =============================================================================
// Minimal Pure-Rust HTTPS/1.1 GET Client (tokio + rustls-rustcrypto)
// =============================================================================

struct ParsedUrl {
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("Unsupported URL scheme: {}", url));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };

    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        if let Ok(port_num) = p.parse::<u16>() {
            (h.to_string(), port_num)
        } else {
            (authority.to_string(), default_port)
        }
    } else {
        (authority.to_string(), default_port)
    };

    if host.is_empty() {
        return Err(format!("Empty host in URL: {}", url));
    }

    Ok(ParsedUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

fn build_tls_connector() -> Result<TlsConnector, String> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let native_certs = rustls_native_certs::load_native_certs();
    for cert in native_certs.certs {
        let _ = root_store.add(cert);
    }

    let provider = Arc::new(rustls_rustcrypto::provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config error: {}", e))?
        .with_root_certificates(root_store)
        .with_no_client_auth();

    Ok(TlsConnector::from(Arc::new(config)))
}

async fn https_get<F>(initial_url: &str, mut on_progress: F) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, Option<u64>),
{
    let connector = build_tls_connector()?;
    let mut current_url = initial_url.to_string();

    for _hop in 0..=MAX_REDIRECTS {
        let parsed = parse_url(&current_url)?;
        let addr = format!("{}:{}", parsed.host, parsed.port);
        let tcp = TcpStream::connect(&addr)
            .await
            .map_err(|e| format!("Connection to {} failed: {}", parsed.host, e))?;

        let request = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}\r\n\
             User-Agent: mqtt-client/{}\r\n\
             Accept: application/vnd.github+json, application/octet-stream, */*\r\n\
             Accept-Encoding: identity\r\n\
             Connection: close\r\n\r\n",
            parsed.path_and_query, parsed.host, CURRENT_VERSION
        );

        let response = if parsed.is_https {
            let server_name = ServerName::try_from(parsed.host.clone())
                .map_err(|_| format!("Invalid TLS server name: {}", parsed.host))?;
            let mut tls = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| format!("TLS handshake with {} failed: {}", parsed.host, e))?;
            tls.write_all(request.as_bytes())
                .await
                .map_err(|e| format!("Failed to send HTTPS request: {}", e))?;
            tls.flush()
                .await
                .map_err(|e| format!("Failed to flush HTTPS request: {}", e))?;
            read_http_response(&mut tls, &mut on_progress).await?
        } else {
            let mut tcp = tcp;
            tcp.write_all(request.as_bytes())
                .await
                .map_err(|e| format!("Failed to send HTTP request: {}", e))?;
            tcp.flush()
                .await
                .map_err(|e| format!("Failed to flush HTTP request: {}", e))?;
            read_http_response(&mut tcp, &mut on_progress).await?
        };

        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = response.location {
                current_url = if loc.starts_with("http://") || loc.starts_with("https://") {
                    loc
                } else if loc.starts_with('/') {
                    let scheme = if parsed.is_https { "https" } else { "http" };
                    format!("{}://{}:{}{}", scheme, parsed.host, parsed.port, loc)
                } else {
                    return Err(format!("Unsupported redirect Location: {}", loc));
                };
                continue;
            }
        }

        if response.status < 200 || response.status >= 300 {
            return Err(format!(
                "HTTP {} while fetching {}",
                response.status, parsed.host
            ));
        }

        return Ok(response.body);
    }

    Err("Too many HTTP redirects.".to_string())
}

struct HttpResponse {
    status: u16,
    location: Option<String>,
    body: Vec<u8>,
}

async fn read_http_response<S, F>(
    stream: &mut S,
    on_progress: &mut F,
) -> Result<HttpResponse, String>
where
    S: AsyncRead + Unpin,
    F: FnMut(u64, Option<u64>),
{
    let mut header_buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;

    loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("Failed reading HTTP response headers: {}", e))?;
        if n == 0 {
            return Err("Unexpected EOF while reading HTTP response headers.".to_string());
        }
        header_buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&header_buf) {
            header_end = pos;
            break;
        }
        if header_buf.len() > 64 * 1024 {
            return Err("HTTP response headers exceeded 64 KiB.".to_string());
        }
    }

    let header_str = std::str::from_utf8(&header_buf[..header_end])
        .map_err(|_| "HTTP response headers were not valid UTF-8.".to_string())?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| "Missing HTTP status line.".to_string())?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("Invalid HTTP status line: {}", status_line))?;

    let mut content_length: Option<u64> = None;
    let mut is_chunked = false;
    let mut location: Option<String> = None;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => {
                    content_length = val.parse::<u64>().ok();
                }
                "transfer-encoding" => {
                    if val.to_ascii_lowercase().contains("chunked") {
                        is_chunked = true;
                    }
                }
                "location" => {
                    location = Some(val.to_string());
                }
                _ => {}
            }
        }
    }

    // Redirect responses don't need their body downloaded.
    if matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Ok(HttpResponse {
            status,
            location,
            body: Vec::new(),
        });
    }

    let mut leftover = header_buf[header_end + 4..].to_vec();

    let body = if is_chunked {
        read_chunked_body(stream, &mut leftover, on_progress).await?
    } else if let Some(expected) = content_length {
        if expected > MAX_BODY_BYTES {
            return Err(format!(
                "Response body of {} bytes exceeds the {} MiB limit.",
                expected,
                MAX_BODY_BYTES / (1024 * 1024)
            ));
        }
        let mut body = Vec::with_capacity((expected as usize).min(32 * 1024 * 1024));
        body.extend_from_slice(&leftover);
        on_progress(body.len() as u64, Some(expected));
        let mut buf = [0u8; 16384];
        while (body.len() as u64) < expected {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("Failed reading HTTP body: {}", e))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
            on_progress(body.len() as u64, Some(expected));
        }
        body
    } else {
        let mut body = leftover;
        on_progress(body.len() as u64, None);
        let mut buf = [0u8; 16384];
        loop {
            if body.len() as u64 > MAX_BODY_BYTES {
                return Err("Response body exceeds the 64 MiB limit.".to_string());
            }
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("Failed reading HTTP body: {}", e))?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
            on_progress(body.len() as u64, None);
        }
        body
    };

    Ok(HttpResponse {
        status,
        location,
        body,
    })
}

async fn read_chunked_body<S, F>(
    stream: &mut S,
    buf: &mut Vec<u8>,
    on_progress: &mut F,
) -> Result<Vec<u8>, String>
where
    S: AsyncRead + Unpin,
    F: FnMut(u64, Option<u64>),
{
    let mut out = Vec::new();
    let mut tmp = [0u8; 16384];

    loop {
        // Ensure we have the chunk size line ending in \r\n.
        let line_end = loop {
            if let Some(pos) = find_crlf(buf) {
                break pos;
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("Failed reading chunked response: {}", e))?;
            if n == 0 {
                return Err("Unexpected EOF in chunked response.".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        };

        let size_str = std::str::from_utf8(&buf[..line_end])
            .map_err(|_| "Invalid chunk size line.".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("Invalid hex chunk size: '{}'", size_str))?;

        buf.drain(..line_end + 2);

        if chunk_size == 0 {
            break;
        }

        if out.len() as u64 + chunk_size as u64 > MAX_BODY_BYTES {
            return Err("Chunked response body exceeds the 64 MiB limit.".to_string());
        }

        // Wait until we have `chunk_size + 2` (data + trailing \r\n).
        while buf.len() < chunk_size + 2 {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("Failed reading chunk data: {}", e))?;
            if n == 0 {
                return Err("Unexpected EOF inside chunk payload.".to_string());
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        out.extend_from_slice(&buf[..chunk_size]);
        buf.drain(..chunk_size + 2);
        on_progress(out.len() as u64, None);
    }

    Ok(out)
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_compare_semver() {
        assert_eq!(parse_semver("0.4.1"), Some((0, 4, 1)));
        assert_eq!(parse_semver("v0.5.0"), Some((0, 5, 0)));
        assert_eq!(parse_semver("V1.2.3-rc1"), Some((1, 2, 3)));
        assert!(is_newer_version("0.4.1", "v0.4.2"));
        assert!(is_newer_version("0.4.1", "v0.5.0"));
        assert!(is_newer_version("0.4.1", "1.0.0"));
        assert!(!is_newer_version("0.4.1", "v0.4.1"));
        assert!(!is_newer_version("0.4.1", "v0.3.9"));
    }

    #[test]
    fn test_parse_url() {
        let u = parse_url("https://api.github.com/repos/githubcdr/mqtt-client/releases/latest")
            .unwrap();
        assert!(u.is_https);
        assert_eq!(u.host, "api.github.com");
        assert_eq!(u.port, 443);
        assert_eq!(
            u.path_and_query,
            "/repos/githubcdr/mqtt-client/releases/latest"
        );
    }
}
