use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::models::{
    AppEvent, DownloadOptions, OutputFormat, PlaylistData, ToolPaths, TrackItem, TrackStatus,
    YtDlpRunner,
};
use crate::tools::configure_no_window;
use crate::util::parse_playlist_json;

/// Structured stdout line emitted by a batched `yt-dlp` worker.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchOutputEvent {
    Start(String),
    Progress(String, f32),
    Done(String),
}

fn push_common_options(
    args: &mut Vec<String>,
    use_android: bool,
    cookies: Option<&Path>,
    js_runtime: Option<&(String, PathBuf)>,
) {
    if let Some((runtime_name, runtime_path)) = js_runtime {
        args.push("--js-runtimes".to_string());
        args.push(format!("{runtime_name}:{}", runtime_path.display()));
    }
    if use_android {
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=default,android".to_string());
    }
    if let Some(cookie_path) = cookies {
        args.push("--cookies".to_string());
        args.push(cookie_path.to_string_lossy().into_owned());
    }
}

/// Returns true for non-fatal, repetitive `yt-dlp` warning noise that should not clutter the log.
pub fn is_ignorable_ytdlp_warning(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("no supported javascript runtime could be found")
}

/// Builds `yt-dlp` arguments for fetching flat playlist JSON metadata.
pub fn build_fetch_playlist_args(
    url: &str,
    use_android: bool,
    cookies: Option<&Path>,
    js_runtime: Option<&(String, PathBuf)>,
) -> Vec<String> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--flat-playlist".to_string(),
        "--dump-single-json".to_string(),
    ];
    push_common_options(&mut args, use_android, cookies, js_runtime);
    args.push(url.trim().to_string());
    args
}

/// Builds `yt-dlp` arguments for downloading a batch file (`-a`) of track URLs in one process.
pub fn build_download_batch_args(
    batch_file: &Path,
    output_dir: &Path,
    options: &DownloadOptions,
    ffmpeg_path: Option<&Path>,
    js_runtime: Option<&(String, PathBuf)>,
) -> Vec<String> {
    let output_template = output_dir
        .join("%(title).200B.%(ext)s")
        .to_string_lossy()
        .into_owned();

    let mut args = vec![
        "--ignore-config".to_string(),
        "--no-playlist".to_string(),
        "--no-abort-on-error".to_string(),
        "--no-simulate".to_string(),
        "--no-update".to_string(),
        "--newline".to_string(),
        "--progress".to_string(),
        "-N".to_string(),
        "2".to_string(),
        "--retries".to_string(),
        "5".to_string(),
        "--fragment-retries".to_string(),
        "5".to_string(),
        "--retry-sleep".to_string(),
        "http:2".to_string(),
        "--extractor-retries".to_string(),
        "5".to_string(),
        "--socket-timeout".to_string(),
        "30".to_string(),
        "--print".to_string(),
        "before_dl:YTM_START:%(id)s".to_string(),
        "--print".to_string(),
        "after_move:YTM_DONE:%(id)s".to_string(),
        "--progress-template".to_string(),
        "download:YTM_PROG:%(info.id)s:%(progress._percent_str)s".to_string(),
        "-o".to_string(),
        output_template,
    ];

    if let Some(ff) = ffmpeg_path {
        args.push("--ffmpeg-location".to_string());
        args.push(ff.to_string_lossy().into_owned());
    }

    match options.format {
        OutputFormat::Mp3 => {
            args.push("-x".to_string());
            args.push("--audio-format".to_string());
            args.push("mp3".to_string());
            args.push("--audio-quality".to_string());
            args.push(options.mp3_quality.min(9).to_string());
        }
        OutputFormat::Mp4 => {
            args.push("-f".to_string());
            args.push(options.mp4_quality.format_selector().to_string());
            args.push("--merge-output-format".to_string());
            args.push("mp4".to_string());
        }
    }

    if options.embed_thumbnail {
        args.push("--embed-thumbnail".to_string());
    }
    if options.add_metadata {
        args.push("--add-metadata".to_string());
    }

    push_common_options(
        &mut args,
        options.use_android_fallback,
        options.cookies_path.as_deref(),
        js_runtime,
    );

    args.push("-a".to_string());
    args.push(batch_file.to_string_lossy().into_owned());
    args
}

/// Parses structured `YTM_START:` / `YTM_PROG:` / `YTM_DONE:` lines emitted by `yt-dlp`.
pub fn parse_batch_output_line(line: &str) -> Option<BatchOutputEvent> {
    let trimmed = line.trim();
    if let Some(id) = trimmed.strip_prefix("YTM_START:") {
        let id = id.trim();
        if !id.is_empty() {
            return Some(BatchOutputEvent::Start(id.to_string()));
        }
        return None;
    }

    if let Some(id) = trimmed.strip_prefix("YTM_DONE:") {
        let id = id.trim();
        if !id.is_empty() {
            return Some(BatchOutputEvent::Done(id.to_string()));
        }
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("YTM_PROG:") {
        let (id_part, pct_part) = rest.split_once(':')?;
        let id = id_part.trim();
        if id.is_empty() {
            return None;
        }
        let before_pct = pct_part.split('%').next().unwrap_or(pct_part);
        let numeric: String = before_pct
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if numeric.is_empty() {
            return None;
        }
        let pct: f32 = numeric.parse().ok()?;
        if pct.is_finite() {
            return Some(BatchOutputEvent::Progress(
                id.to_string(),
                pct.clamp(0.0, 100.0),
            ));
        }
    }

    None
}

fn build_yt_dlp_command(runner: &YtDlpRunner, args: &[String]) -> Command {
    let mut cmd = match runner {
        YtDlpRunner::Binary(path) => Command::new(path),
        YtDlpRunner::PythonModule(py) => {
            let mut c = Command::new(py);
            c.args(["-m", "yt_dlp"]);
            c
        }
    };
    cmd.args(args);
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("PYTHONUTF8", "1");
    configure_no_window(&mut cmd);
    cmd
}

/// Fetches and parses playlist entries without downloading media.
pub fn fetch_playlist(
    runner: &YtDlpRunner,
    url: &str,
    use_android: bool,
    cookies: Option<&Path>,
    js_runtime: Option<&(String, PathBuf)>,
) -> Result<PlaylistData, String> {
    let args = build_fetch_playlist_args(url, use_android, cookies, js_runtime);
    let mut cmd = build_yt_dlp_command(runner, &args);

    let output = cmd
        .output()
        .map_err(|e| format!("yt-dlp 실행 실패: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            format!("yt-dlp가 오류 코드({})로 종료되었습니다.", output.status)
        } else {
            format!("플레이리스트 조회 실패:\n{detail}")
        });
    }

    let raw_json = String::from_utf8_lossy(&output.stdout);
    parse_playlist_json(&raw_json, url)
}

/// Downloads selected tracks using `concurrency` parallel worker processes,
/// each processing a batch URL file via a single `yt-dlp` invocation (`-a` + `-N 4`).
#[allow(clippy::too_many_arguments)]
pub fn run_download_batch(
    tracks: Vec<TrackItem>,
    output_dir: PathBuf,
    options: DownloadOptions,
    tools: ToolPaths,
    cancel_flag: Arc<AtomicBool>,
    tx: Sender<AppEvent>,
    ctx: egui::Context,
) {
    let Some(runner) = tools.yt_dlp.clone() else {
        let _ = tx.send(AppEvent::LogLine(
            "[ERROR] yt-dlp를 찾을 수 없습니다. 먼저 도구를 설치해주세요.".to_string(),
        ));
        let _ = tx.send(AppEvent::DownloadBatchFinished {
            succeeded: 0,
            failed: tracks.len(),
            cancelled: false,
        });
        ctx.request_repaint();
        return;
    };

    if let Err(e) = fs::create_dir_all(&output_dir) {
        let _ = tx.send(AppEvent::LogLine(format!(
            "[ERROR] 출력 폴더 생성 실패 ({}): {e}",
            output_dir.display()
        )));
        let _ = tx.send(AppEvent::DownloadBatchFinished {
            succeeded: 0,
            failed: tracks.len(),
            cancelled: false,
        });
        ctx.request_repaint();
        return;
    }

    if tracks.is_empty() {
        let _ = tx.send(AppEvent::DownloadBatchFinished {
            succeeded: 0,
            failed: 0,
            cancelled: false,
        });
        ctx.request_repaint();
        return;
    }

    let worker_count = options.concurrency.clamp(1, 6).min(tracks.len());
    let _ = tx.send(AppEvent::LogLine(format!(
        "=== 다운로드 시작 ({}개 항목, 동시 워커 {}개, -N 2) -> {} ===",
        tracks.len(),
        worker_count,
        output_dir.display()
    )));
    ctx.request_repaint();

    let mut chunks: Vec<Vec<TrackItem>> = vec![Vec::new(); worker_count];
    for (i, track) in tracks.into_iter().enumerate() {
        chunks[i % worker_count].push(track);
    }

    let mut handles = Vec::with_capacity(worker_count);
    for (worker_id, chunk) in chunks.into_iter().enumerate() {
        let runner = runner.clone();
        let output_dir = output_dir.clone();
        let options = options.clone();
        let ffmpeg_path = tools.ffmpeg.clone();
        let js_runtime = tools.js_runtime.clone();
        let cancel_flag = Arc::clone(&cancel_flag);
        let tx = tx.clone();
        let ctx = ctx.clone();

        handles.push(thread::spawn(move || {
            run_worker_chunk(
                worker_id + 1,
                chunk,
                &runner,
                &output_dir,
                &options,
                ffmpeg_path.as_deref(),
                js_runtime.as_ref(),
                &cancel_flag,
                &tx,
                &ctx,
            )
        }));
    }

    let mut total_succeeded = 0usize;
    let mut total_failed = 0usize;
    let mut any_cancelled = false;

    for handle in handles {
        match handle.join() {
            Ok((ok_cnt, fail_cnt, was_cancelled)) => {
                total_succeeded += ok_cnt;
                total_failed += fail_cnt;
                any_cancelled |= was_cancelled;
            }
            Err(_) => {
                any_cancelled = true;
            }
        }
    }

    let _ = tx.send(AppEvent::DownloadBatchFinished {
        succeeded: total_succeeded,
        failed: total_failed,
        cancelled: any_cancelled,
    });
    ctx.request_repaint();
}

#[allow(clippy::too_many_arguments)]
fn run_worker_chunk(
    worker_id: usize,
    chunk: Vec<TrackItem>,
    runner: &YtDlpRunner,
    output_dir: &Path,
    options: &DownloadOptions,
    ffmpeg_path: Option<&Path>,
    js_runtime: Option<&(String, PathBuf)>,
    cancel_flag: &AtomicBool,
    tx: &Sender<AppEvent>,
    ctx: &egui::Context,
) -> (usize, usize, bool) {
    if cancel_flag.load(Ordering::Relaxed) {
        for t in &chunk {
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: t.index,
                status: TrackStatus::Failed("사용자 취소".to_string()),
            });
        }
        return (0, chunk.len(), true);
    }

    let batch_file = std::env::temp_dir().join(format!(
        "ytm_dl_batch_{}_{}.txt",
        std::process::id(),
        worker_id
    ));
    let url_lines: String = chunk
        .iter()
        .map(|t| t.webpage_url.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    if let Err(e) = fs::write(&batch_file, url_lines) {
        let reason = format!("배치 목록 파일 작성 실패: {e}");
        let _ = tx.send(AppEvent::LogLine(format!("[W{worker_id} ERROR] {reason}")));
        for t in &chunk {
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: t.index,
                status: TrackStatus::Failed(reason.clone()),
            });
        }
        return (0, chunk.len(), false);
    }

    if worker_id > 1 {
        let delay_ms = ((worker_id - 1) as u64) * 500;
        let mut elapsed = 0u64;
        while elapsed < delay_ms {
            if cancel_flag.load(Ordering::Relaxed) {
                for t in &chunk {
                    let _ = tx.send(AppEvent::TrackStatusUpdated {
                        index: t.index,
                        status: TrackStatus::Failed("사용자 취소".to_string()),
                    });
                }
                return (0, chunk.len(), true);
            }
            let step = (delay_ms - elapsed).min(100);
            thread::sleep(Duration::from_millis(step));
            elapsed += step;
        }
    }

    let mut id_to_track: HashMap<String, (usize, String)> = HashMap::new();
    for t in &chunk {
        if !t.id.is_empty() {
            id_to_track.insert(t.id.clone(), (t.index, t.title.clone()));
        }
    }
    let id_to_track = Arc::new(id_to_track);
    let done_ids = Arc::new(Mutex::new(HashSet::<String>::new()));
    let failed_map = Arc::new(Mutex::new(HashMap::<String, String>::new()));
    let current_id = Arc::new(Mutex::new(None::<String>));

    let args = build_download_batch_args(&batch_file, output_dir, options, ffmpeg_path, js_runtime);
    let mut cmd = build_yt_dlp_command(runner, &args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&batch_file);
            let reason = format!("yt-dlp 실행 실패: {e}");
            let _ = tx.send(AppEvent::LogLine(format!("[W{worker_id} ERROR] {reason}")));
            for t in &chunk {
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: t.index,
                    status: TrackStatus::Failed(reason.clone()),
                });
            }
            return (0, chunk.len(), false);
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let ctx_out = ctx.clone();
    let id_map_out = Arc::clone(&id_to_track);
    let done_ids_out = Arc::clone(&done_ids);
    let current_id_out = Arc::clone(&current_id);
    let out_handle = stdout.map(|pipe| {
        thread::spawn(move || {
            let reader = BufReader::new(pipe);
            let mut last_pct_by_id: HashMap<String, f32> = HashMap::new();
            for line in reader.lines().map_while(Result::ok) {
                if let Some(ev) = parse_batch_output_line(&line) {
                    match ev {
                        BatchOutputEvent::Start(id) => {
                            if let Ok(mut cur) = current_id_out.lock() {
                                *cur = Some(id.clone());
                            }
                            if let Some((idx, title)) = id_map_out.get(&id) {
                                last_pct_by_id.insert(id, 0.0);
                                let _ = tx_out.send(AppEvent::TrackStatusUpdated {
                                    index: *idx,
                                    status: TrackStatus::Downloading(0.0),
                                });
                                let _ = tx_out.send(AppEvent::LogLine(format!(
                                    "[W{worker_id} #{idx}] 시작: {title}"
                                )));
                                ctx_out.request_repaint();
                            }
                        }
                        BatchOutputEvent::Progress(id, pct) => {
                            if let Some((idx, _)) = id_map_out.get(&id) {
                                let prev = last_pct_by_id.get(&id).copied().unwrap_or(-10.0);
                                if pct >= 99.9 || (pct - prev).abs() >= 1.0 {
                                    last_pct_by_id.insert(id, pct);
                                    let _ = tx_out.send(AppEvent::TrackStatusUpdated {
                                        index: *idx,
                                        status: TrackStatus::Downloading(pct),
                                    });
                                    ctx_out.request_repaint();
                                }
                            }
                        }
                        BatchOutputEvent::Done(id) => {
                            if let Some((idx, title)) = id_map_out.get(&id) {
                                if let Ok(mut set) = done_ids_out.lock() {
                                    set.insert(id);
                                }
                                let _ = tx_out.send(AppEvent::TrackStatusUpdated {
                                    index: *idx,
                                    status: TrackStatus::Done,
                                });
                                let _ = tx_out.send(AppEvent::LogLine(format!(
                                    "[W{worker_id} #{idx}] 완료: {title}"
                                )));
                                ctx_out.request_repaint();
                            }
                        }
                    }
                    continue;
                }

                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    if trimmed.contains("has already been downloaded") {
                        if let Some(id) = current_id_out.lock().ok().and_then(|g| g.clone()) {
                            if let Some((idx, _)) = id_map_out.get(&id) {
                                if let Ok(mut set) = done_ids_out.lock() {
                                    set.insert(id);
                                }
                                let _ = tx_out.send(AppEvent::TrackStatusUpdated {
                                    index: *idx,
                                    status: TrackStatus::Done,
                                });
                            }
                        }
                    }
                    let _ = tx_out.send(AppEvent::LogLine(format!("[W{worker_id}] {trimmed}")));
                    ctx_out.request_repaint();
                }
            }
        })
    });

    let tx_err = tx.clone();
    let ctx_err = ctx.clone();
    let id_map_err = Arc::clone(&id_to_track);
    let failed_map_err = Arc::clone(&failed_map);
    let current_id_err = Arc::clone(&current_id);
    let err_handle = stderr.map(|pipe| {
        thread::spawn(move || -> Option<String> {
            let reader = BufReader::new(pipe);
            let mut last_err: Option<String> = None;
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim().to_string();
                if !trimmed.is_empty() && !is_ignorable_ytdlp_warning(&trimmed) {
                    last_err = Some(trimmed.clone());
                    if trimmed.starts_with("ERROR:") {
                        if let Some(id) = current_id_err.lock().ok().and_then(|g| g.clone()) {
                            if let Ok(mut map) = failed_map_err.lock() {
                                map.insert(id.clone(), trimmed.clone());
                            }
                            if let Some((idx, _)) = id_map_err.get(&id) {
                                let _ = tx_err.send(AppEvent::TrackStatusUpdated {
                                    index: *idx,
                                    status: TrackStatus::Failed(trimmed.clone()),
                                });
                            }
                        }
                    }
                    let _ = tx_err.send(AppEvent::LogLine(format!(
                        "[W{worker_id} stderr] {trimmed}"
                    )));
                    ctx_err.request_repaint();
                }
            }
            last_err
        })
    });

    let mut was_cancelled = false;
    let exit_status = loop {
        if cancel_flag.load(Ordering::Relaxed) {
            was_cancelled = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(_) => break child.wait().ok(),
        }
    };

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    let last_err = err_handle.and_then(|h| h.join().ok()).flatten();
    let _ = fs::remove_file(&batch_file);

    let finished_ids = done_ids
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let failed_by_id = failed_map
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let process_ok = !was_cancelled && exit_status.map(|s| s.success()).unwrap_or(false);

    for t in &chunk {
        if !t.id.is_empty() {
            if let Some(reason) = failed_by_id.get(&t.id) {
                failed += 1;
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: t.index,
                    status: TrackStatus::Failed(reason.clone()),
                });
                continue;
            }
            if finished_ids.contains(&t.id) {
                succeeded += 1;
                continue;
            }
        }

        if was_cancelled {
            failed += 1;
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: t.index,
                status: TrackStatus::Failed("사용자 취소".to_string()),
            });
        } else if process_ok {
            succeeded += 1;
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: t.index,
                status: TrackStatus::Done,
            });
        } else {
            failed += 1;
            let reason = last_err
                .clone()
                .or_else(|| exit_status.map(|s| format!("종료 코드: {s}")))
                .unwrap_or_else(|| "다운로드 실패".to_string());
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: t.index,
                status: TrackStatus::Failed(reason),
            });
        }
    }
    ctx.request_repaint();

    (succeeded, failed, was_cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Mp4Quality;

    fn sample_options(format: OutputFormat) -> DownloadOptions {
        DownloadOptions {
            format,
            mp3_quality: 0,
            mp4_quality: Mp4Quality::P1080,
            output_base_dir: PathBuf::from("C:/Downloads"),
            create_playlist_subfolder: true,
            embed_thumbnail: true,
            add_metadata: true,
            use_android_fallback: false,
            cookies_path: None,
            concurrency: 4,
        }
    }

    #[test]
    fn builds_mp3_batch_download_command_correctly() {
        let mut opts = sample_options(OutputFormat::Mp3);
        opts.mp3_quality = 2;
        opts.use_android_fallback = true;
        opts.cookies_path = Some(PathBuf::from("C:/cookies.txt"));

        let js_rt = ("deno".to_string(), PathBuf::from("C:/bin/deno.exe"));
        let args = build_download_batch_args(
            Path::new("C:/temp/batch.txt"),
            Path::new("C:/Downloads/Playlist"),
            &opts,
            Some(Path::new("C:/bin/ffmpeg.exe")),
            Some(&js_rt),
        );

        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.contains(&"--no-abort-on-error".to_string()));
        assert!(args.contains(&"--no-simulate".to_string()));
        assert!(args.contains(&"--no-update".to_string()));
        assert!(args.contains(&"--ignore-config".to_string()));
        assert!(args.windows(2).any(|w| w == ["-N", "2"]));
        assert!(args.windows(2).any(|w| w == ["--retries", "5"]));
        assert!(args.windows(2).any(|w| w == ["--fragment-retries", "5"]));
        assert!(args.windows(2).any(|w| w == ["--retry-sleep", "http:2"]));
        assert!(args.contains(&"after_move:YTM_DONE:%(id)s".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w == ["--js-runtimes", "deno:C:/bin/deno.exe"]));
        assert!(args.contains(&"-x".to_string()));
        assert!(args.contains(&"--audio-format".to_string()));
        assert!(args.contains(&"mp3".to_string()));
        assert!(args.contains(&"--audio-quality".to_string()));
        assert!(args.contains(&"2".to_string()));
        assert!(args.contains(&"--embed-thumbnail".to_string()));
        assert!(args.contains(&"--add-metadata".to_string()));
        assert!(args.contains(&"--ffmpeg-location".to_string()));
        assert!(args.contains(&"C:/bin/ffmpeg.exe".to_string()));
        assert!(args.contains(&"youtube:player_client=default,android".to_string()));
        assert!(args.contains(&"--cookies".to_string()));
        assert!(args.contains(&"C:/cookies.txt".to_string()));
        assert!(args
            .windows(2)
            .any(|w| w == ["-a", "C:/temp/batch.txt"]));
    }

    #[test]
    fn builds_mp4_batch_download_command_correctly() {
        let mut opts = sample_options(OutputFormat::Mp4);
        opts.mp4_quality = Mp4Quality::P720;
        opts.embed_thumbnail = false;
        opts.add_metadata = false;

        let args = build_download_batch_args(
            Path::new("C:/temp/batch.txt"),
            Path::new("C:/Downloads/Playlist"),
            &opts,
            None,
            None,
        );

        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.windows(2).any(|w| w == ["-N", "2"]));
        assert!(!args.contains(&"--js-runtimes".to_string()));
        assert!(!args.contains(&"-x".to_string()));
        assert!(!args.contains(&"--audio-format".to_string()));
        assert!(args.contains(&"--merge-output-format".to_string()));
        assert!(args.contains(&"mp4".to_string()));
        assert!(args.contains(&Mp4Quality::P720.format_selector().to_string()));
        assert!(!args.contains(&"--embed-thumbnail".to_string()));
        assert!(!args.contains(&"--add-metadata".to_string()));
        assert!(!args.contains(&"--ffmpeg-location".to_string()));
    }

    #[test]
    fn filters_js_runtime_deprecation_warning() {
        assert!(is_ignorable_ytdlp_warning(
            "WARNING: [youtube] No supported JavaScript runtime could be found. Only deno is enabled by default;"
        ));
        assert!(!is_ignorable_ytdlp_warning("ERROR: Video unavailable"));
    }

    #[test]
    fn parses_batch_output_events() {
        assert_eq!(
            parse_batch_output_line("YTM_START:dQw4w9WgXcQ"),
            Some(BatchOutputEvent::Start("dQw4w9WgXcQ".to_string()))
        );
        assert_eq!(
            parse_batch_output_line("YTM_PROG:dQw4w9WgXcQ: 45.2%"),
            Some(BatchOutputEvent::Progress("dQw4w9WgXcQ".to_string(), 45.2))
        );
        assert_eq!(
            parse_batch_output_line("YTM_PROG:dQw4w9WgXcQ:NA"),
            None
        );
        assert_eq!(
            parse_batch_output_line("YTM_DONE:dQw4w9WgXcQ"),
            Some(BatchOutputEvent::Done("dQw4w9WgXcQ".to_string()))
        );
        assert_eq!(parse_batch_output_line("[download] Destination: foo.mp3"), None);
    }

    #[test]
    fn builds_fetch_playlist_args_with_optional_flags() {
        let args = build_fetch_playlist_args(
            "https://www.youtube.com/playlist?list=PLtest",
            true,
            Some(Path::new("C:/c.txt")),
            None,
        );
        assert_eq!(
            args,
            vec![
                "--ignore-config",
                "--flat-playlist",
                "--dump-single-json",
                "--extractor-args",
                "youtube:player_client=default,android",
                "--cookies",
                "C:/c.txt",
                "https://www.youtube.com/playlist?list=PLtest",
            ]
        );
    }
}
