use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::models::{
    AppEvent, DownloadOptions, OutputFormat, PlaylistData, ToolPaths, TrackItem, TrackStatus,
    YtDlpRunner,
};
use crate::tools::configure_no_window;
use crate::util::{parse_download_progress, parse_playlist_json};

fn push_common_options(args: &mut Vec<String>, use_android: bool, cookies: Option<&Path>) {
    if use_android {
        args.push("--extractor-args".to_string());
        args.push("youtube:player_client=default,android".to_string());
    }
    if let Some(cookie_path) = cookies {
        args.push("--cookies".to_string());
        args.push(cookie_path.to_string_lossy().into_owned());
    }
}

/// Builds `yt-dlp` arguments for fetching flat playlist JSON metadata.
pub fn build_fetch_playlist_args(
    url: &str,
    use_android: bool,
    cookies: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        "--ignore-config".to_string(),
        "--flat-playlist".to_string(),
        "--dump-single-json".to_string(),
    ];
    push_common_options(&mut args, use_android, cookies);
    args.push(url.trim().to_string());
    args
}

/// Builds `yt-dlp` arguments for downloading a single track as MP3 or MP4.
pub fn build_download_track_args(
    track_url: &str,
    output_dir: &Path,
    options: &DownloadOptions,
    ffmpeg_path: Option<&Path>,
) -> Vec<String> {
    let output_template = output_dir
        .join("%(title).200B.%(ext)s")
        .to_string_lossy()
        .into_owned();

    let mut args = vec![
        "--ignore-config".to_string(),
        "--no-playlist".to_string(),
        "--newline".to_string(),
        "--progress".to_string(),
        "--extractor-retries".to_string(),
        "5".to_string(),
        "--socket-timeout".to_string(),
        "30".to_string(),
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
    );

    args.push(track_url.to_string());
    args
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
) -> Result<PlaylistData, String> {
    let args = build_fetch_playlist_args(url, use_android, cookies);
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

/// Sequentially downloads all selected tracks, streaming live progress & log events to the GUI.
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

    let _ = tx.send(AppEvent::LogLine(format!(
        "=== 다운로드 시작 ({}개 항목) -> {} ===",
        tracks.len(),
        output_dir.display()
    )));
    ctx.request_repaint();

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut cancelled = false;

    for track in tracks {
        if cancel_flag.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }

        let _ = tx.send(AppEvent::TrackStatusUpdated {
            index: track.index,
            status: TrackStatus::Downloading(0.0),
        });
        let _ = tx.send(AppEvent::LogLine(format!(
            "[#{idx}] 다운로드 시작: {title}",
            idx = track.index,
            title = track.title
        )));
        ctx.request_repaint();

        let args = build_download_track_args(
            &track.webpage_url,
            &output_dir,
            &options,
            tools.ffmpeg.as_deref(),
        );
        let mut cmd = build_yt_dlp_command(&runner, &args);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                failed += 1;
                let msg = format!("프로세스 실행 실패: {e}");
                let _ = tx.send(AppEvent::LogLine(format!("[ERROR] {msg}")));
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: track.index,
                    status: TrackStatus::Failed(msg),
                });
                ctx.request_repaint();
                continue;
            }
        };

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let tx_out = tx.clone();
        let ctx_out = ctx.clone();
        let track_idx = track.index;
        let out_handle = stdout.map(|pipe| {
            thread::spawn(move || {
                let reader = BufReader::new(pipe);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(pct) = parse_download_progress(&line) {
                        let _ = tx_out.send(AppEvent::TrackStatusUpdated {
                            index: track_idx,
                            status: TrackStatus::Downloading(pct),
                        });
                    }
                    let _ = tx_out.send(AppEvent::LogLine(line));
                    ctx_out.request_repaint();
                }
            })
        });

        let tx_err = tx.clone();
        let ctx_err = ctx.clone();
        let err_handle = stderr.map(|pipe| {
            thread::spawn(move || -> Option<String> {
                let reader = BufReader::new(pipe);
                let mut last_err: Option<String> = None;
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim().to_string();
                    if !trimmed.is_empty() {
                        last_err = Some(trimmed.clone());
                        let _ = tx_err.send(AppEvent::LogLine(format!("[stderr] {trimmed}")));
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
        let last_err = err_handle
            .and_then(|h| h.join().ok())
            .flatten();

        if was_cancelled {
            cancelled = true;
            let _ = tx.send(AppEvent::TrackStatusUpdated {
                index: track.index,
                status: TrackStatus::Failed("사용자 취소".to_string()),
            });
            let _ = tx.send(AppEvent::LogLine("사용자에 의해 다운로드가 중단되었습니다.".to_string()));
            ctx.request_repaint();
            break;
        }

        match exit_status {
            Some(status) if status.success() => {
                succeeded += 1;
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: track.index,
                    status: TrackStatus::Done,
                });
                let _ = tx.send(AppEvent::LogLine(format!(
                    "[#{idx}] 완료: {title}",
                    idx = track.index,
                    title = track.title
                )));
            }
            Some(status) => {
                failed += 1;
                let reason = last_err.unwrap_or_else(|| format!("종료 코드: {status}"));
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: track.index,
                    status: TrackStatus::Failed(reason.clone()),
                });
                let _ = tx.send(AppEvent::LogLine(format!(
                    "[#{idx}] 실패: {reason}",
                    idx = track.index
                )));
            }
            None => {
                failed += 1;
                let reason = "프로세스 종료 상태를 확인할 수 없습니다.".to_string();
                let _ = tx.send(AppEvent::TrackStatusUpdated {
                    index: track.index,
                    status: TrackStatus::Failed(reason),
                });
            }
        }
        ctx.request_repaint();
    }

    let _ = tx.send(AppEvent::DownloadBatchFinished {
        succeeded,
        failed,
        cancelled,
    });
    ctx.request_repaint();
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
        }
    }

    #[test]
    fn builds_mp3_download_command_correctly() {
        let mut opts = sample_options(OutputFormat::Mp3);
        opts.mp3_quality = 2;
        opts.use_android_fallback = true;
        opts.cookies_path = Some(PathBuf::from("C:/cookies.txt"));

        let args = build_download_track_args(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            Path::new("C:/Downloads/Playlist"),
            &opts,
            Some(Path::new("C:/bin/ffmpeg.exe")),
        );

        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.contains(&"--ignore-config".to_string()));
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
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );
    }

    #[test]
    fn builds_mp4_download_command_correctly() {
        let mut opts = sample_options(OutputFormat::Mp4);
        opts.mp4_quality = Mp4Quality::P720;
        opts.embed_thumbnail = false;
        opts.add_metadata = false;

        let args = build_download_track_args(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            Path::new("C:/Downloads/Playlist"),
            &opts,
            None,
        );

        assert!(args.contains(&"--no-playlist".to_string()));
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
    fn builds_fetch_playlist_args_with_optional_flags() {
        let args = build_fetch_playlist_args(
            "https://www.youtube.com/playlist?list=PLtest",
            true,
            Some(Path::new("C:/c.txt")),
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
