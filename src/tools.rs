use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use eframe::egui;
use image::imageops::FilterType;

use crate::models::{ToolPaths, YtDlpRunner};

const YT_DLP_RELEASE_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
const FFMPEG_RELEASE_URL: &str =
    "https://github.com/BtbN/ffmpeg-builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Applies `CREATE_NO_WINDOW` on Windows so console child processes do not flash a terminal window.
pub fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Returns `%LOCALAPPDATA%\ytm-downloader-gui\bin`.
pub fn app_bin_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ytm-downloader-gui")
        .join("bin")
}

/// Returns the directory containing the currently running executable.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

fn verify_yt_dlp(runner: &YtDlpRunner) -> Option<String> {
    let mut cmd = match runner {
        YtDlpRunner::Binary(path) => Command::new(path),
        YtDlpRunner::PythonModule(py) => {
            let mut c = Command::new(py);
            c.args(["-m", "yt_dlp"]);
            c
        }
    };
    cmd.args(["--ignore-config", "--version"]);
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUTF8", "1");
    configure_no_window(&mut cmd);

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next()?.trim().to_string();
    if first.is_empty() {
        None
    } else {
        Some(first)
    }
}

fn verify_ffmpeg(path: &Path) -> Option<String> {
    let mut cmd = Command::new(path);
    cmd.arg("-version");
    configure_no_window(&mut cmd);

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or("").trim().to_string();
    Some(first)
}

/// Detects `yt-dlp` and `ffmpeg` across exe directory, app local bin, PATH, and Python module fallback.
pub fn detect_tools() -> ToolPaths {
    let mut result = ToolPaths::default();
    let bin_dir = app_bin_dir();
    let cur_exe_dir = exe_dir();

    // 1. Detect yt-dlp
    let mut yt_candidates: Vec<YtDlpRunner> = Vec::new();
    if let Some(ref dir) = cur_exe_dir {
        let local = dir.join("yt-dlp.exe");
        if local.is_file() {
            yt_candidates.push(YtDlpRunner::Binary(local));
        }
    }
    let app_yt = bin_dir.join("yt-dlp.exe");
    if app_yt.is_file() {
        yt_candidates.push(YtDlpRunner::Binary(app_yt));
    }
    if let Ok(path_yt) = which::which("yt-dlp") {
        yt_candidates.push(YtDlpRunner::Binary(path_yt));
    }
    for py_name in ["python", "python3"] {
        if let Ok(py_path) = which::which(py_name) {
            yt_candidates.push(YtDlpRunner::PythonModule(py_path));
        }
    }

    for candidate in yt_candidates {
        if let Some(version) = verify_yt_dlp(&candidate) {
            result.yt_dlp = Some(candidate);
            result.yt_dlp_version = Some(version);
            break;
        }
    }

    // 2. Detect ffmpeg
    let mut ff_candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref dir) = cur_exe_dir {
        let local = dir.join("ffmpeg.exe");
        if local.is_file() {
            ff_candidates.push(local);
        }
    }
    let app_ff = bin_dir.join("ffmpeg.exe");
    if app_ff.is_file() {
        ff_candidates.push(app_ff);
    }
    if let Ok(path_ff) = which::which("ffmpeg") {
        ff_candidates.push(path_ff);
    }

    for candidate in ff_candidates {
        if let Some(version) = verify_ffmpeg(&candidate) {
            result.ffmpeg = Some(candidate);
            result.ffmpeg_version = Some(version);
            break;
        }
    }

    // 3. Silently detect an already-installed JS runtime if present on the machine.
    for runtime_name in ["deno", "node", "bun"] {
        if let Ok(path) = which::which(runtime_name) {
            result.js_runtime = Some((runtime_name.to_string(), path));
            break;
        }
    }

    result
}

fn build_http_agent() -> Result<ureq::Agent, String> {
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("TLS 커넥터 초기화 실패: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .build())
}

fn download_to_temp_file<F>(
    url: &str,
    dest_tmp: &Path,
    label: &str,
    mut progress_cb: F,
) -> Result<(), String>
where
    F: FnMut(String),
{
    let agent = build_http_agent()?;
    let resp = agent
        .get(url)
        .set("User-Agent", "ytm-downloader-gui/0.1")
        .call()
        .map_err(|e| format!("{label} 다운로드 요청 실패: {e}"))?;

    let total_size: Option<u64> = resp
        .header("Content-Length")
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.into_reader();
    let mut out = File::create(dest_tmp)
        .map_err(|e| format!("임시 파일 생성 실패 ({}): {e}", dest_tmp.display()))?;

    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_reported_pct: i64 = -1;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("{label} 다운로드 중 읽기 오류: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("{label} 파일 쓰기 오류: {e}"))?;
        downloaded += n as u64;

        if let Some(total) = total_size.filter(|&t| t > 0) {
            let pct = ((downloaded as f64 / total as f64) * 100.0).min(100.0) as i64;
            if pct != last_reported_pct && (pct % 5 == 0 || pct == 100) {
                last_reported_pct = pct;
                let mb_done = downloaded as f64 / (1024.0 * 1024.0);
                let mb_total = total as f64 / (1024.0 * 1024.0);
                progress_cb(format!(
                    "{label} 다운로드 중... {pct}% ({mb_done:.1} / {mb_total:.1} MB)"
                ));
            }
        } else if downloaded % (2 * 1024 * 1024) < n as u64 {
            let mb_done = downloaded as f64 / (1024.0 * 1024.0);
            progress_cb(format!("{label} 다운로드 중... ({mb_done:.1} MB)"));
        }
    }

    out.flush()
        .map_err(|e| format!("{label} 파일 플러시 오류: {e}"))?;
    Ok(())
}

/// Downloads or updates `yt-dlp.exe` into `%LOCALAPPDATA%\ytm-downloader-gui\bin\yt-dlp.exe`.
pub fn install_yt_dlp<F>(mut progress_cb: F) -> Result<PathBuf, String>
where
    F: FnMut(String),
{
    let bin_dir = app_bin_dir();
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("도구 디렉터리 생성 실패 ({}): {e}", bin_dir.display()))?;

    let target = bin_dir.join("yt-dlp.exe");
    let tmp = bin_dir.join("yt-dlp.exe.tmp");
    let _ = fs::remove_file(&tmp);

    progress_cb("yt-dlp.exe 다운로드 시작...".to_string());
    if let Err(e) = download_to_temp_file(YT_DLP_RELEASE_URL, &tmp, "yt-dlp.exe", &mut progress_cb)
    {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("yt-dlp.exe 설치(이동) 실패: {e}"));
    }

    progress_cb(format!("yt-dlp.exe 설치 완료: {}", target.display()));
    Ok(target)
}

/// Downloads `ffmpeg.exe` from BtbN builds zip and extracts only `*/bin/ffmpeg.exe` safely.
pub fn install_ffmpeg<F>(mut progress_cb: F) -> Result<PathBuf, String>
where
    F: FnMut(String),
{
    let bin_dir = app_bin_dir();
    fs::create_dir_all(&bin_dir)
        .map_err(|e| format!("도구 디렉터리 생성 실패 ({}): {e}", bin_dir.display()))?;

    let zip_tmp = bin_dir.join("ffmpeg_temp.zip.tmp");
    let exe_tmp = bin_dir.join("ffmpeg.exe.tmp");
    let target = bin_dir.join("ffmpeg.exe");
    let _ = fs::remove_file(&zip_tmp);
    let _ = fs::remove_file(&exe_tmp);

    progress_cb("ffmpeg Windows 빌드 다운로드 시작...".to_string());
    if let Err(e) = download_to_temp_file(FFMPEG_RELEASE_URL, &zip_tmp, "ffmpeg", &mut progress_cb) {
        let _ = fs::remove_file(&zip_tmp);
        return Err(e);
    }

    progress_cb("ffmpeg 압축 해제 중...".to_string());
    let extract_res = (|| -> Result<(), String> {
        let zip_file =
            File::open(&zip_tmp).map_err(|e| format!("압축 파일 열기 실패: {e}"))?;
        let mut archive =
            zip::ZipArchive::new(zip_file).map_err(|e| format!("ZIP 아카이브 오류: {e}"))?;

        let mut target_idx: Option<usize> = None;
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|e| format!("ZIP 항목 읽기 오류: {e}"))?;
            let normalized = entry.name().replace('\\', "/").to_ascii_lowercase();
            if normalized.ends_with("/bin/ffmpeg.exe") {
                target_idx = Some(i);
                break;
            }
        }

        let idx = target_idx
            .ok_or_else(|| "압축 파일에서 bin/ffmpeg.exe를 찾지 못했습니다.".to_string())?;

        let mut source = archive
            .by_index(idx)
            .map_err(|e| format!("ffmpeg.exe 항목 열기 실패: {e}"))?;
        let mut dest =
            File::create(&exe_tmp).map_err(|e| format!("ffmpeg.exe 임시 파일 생성 실패: {e}"))?;
        io::copy(&mut source, &mut dest)
            .map_err(|e| format!("ffmpeg.exe 추출 중 쓰기 실패: {e}"))?;
        dest.flush()
            .map_err(|e| format!("ffmpeg.exe 플러시 실패: {e}"))?;
        Ok(())
    })();

    let _ = fs::remove_file(&zip_tmp);
    if let Err(e) = extract_res {
        let _ = fs::remove_file(&exe_tmp);
        return Err(e);
    }

    if let Err(e) = fs::rename(&exe_tmp, &target) {
        let _ = fs::remove_file(&exe_tmp);
        return Err(format!("ffmpeg.exe 설치(이동) 실패: {e}"));
    }

    progress_cb(format!("ffmpeg.exe 설치 완료: {}", target.display()));
    Ok(target)
}

/// Fetches and decodes a remote thumbnail image, resizing it to fit 120x68 for crisp list display.
pub fn fetch_thumbnail_image(url: &str) -> Option<egui::ColorImage> {
    let agent = build_http_agent().ok()?;
    let resp = agent
        .get(url)
        .set("User-Agent", "ytm-downloader-gui/0.1")
        .call()
        .ok()?;

    let mut bytes = Vec::with_capacity(64 * 1024);
    let mut reader = resp.into_reader().take(2 * 1024 * 1024);
    reader.read_to_end(&mut bytes).ok()?;

    let img = image::load_from_memory(&bytes).ok()?;
    let resized = img.resize(120, 68, FilterType::Triangle);
    let rgba = resized.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_https_capable_http_agent() {
        assert!(build_http_agent().is_ok());
    }
}
