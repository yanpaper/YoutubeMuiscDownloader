use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;

use crate::models::{
    AppEvent, DownloadOptions, Mp4Quality, OutputFormat, PlaylistData, ToolPaths, TrackItem,
    TrackStatus,
};
use crate::tools::{detect_tools, fetch_thumbnail_image, install_ffmpeg, install_yt_dlp};
use crate::util::{
    default_downloads_dir, format_duration, is_youtube_playlist_url, load_last_downloaded_url,
    parse_blacklist_content, resolve_output_dir, save_last_downloaded_url,
};
use crate::ytdlp::{fetch_playlist, run_download_batch};

const MAX_LOG_LINES: usize = 2000;
const THUMB_WORKERS: usize = 4;
const ROW_CARD_HEIGHT: f32 = 66.0;
const ROW_CARD_SPACING: f32 = 6.0;

enum ThumbnailState {
    Loading,
    Loaded(egui::TextureHandle),
    Failed,
}

pub struct YtmDownloaderApp {
    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    thumb_req_tx: Sender<(String, String)>,
    thumbnails: HashMap<String, ThumbnailState>,

    tools: ToolPaths,
    is_detecting_tools: bool,
    is_installing_tools: bool,
    tool_status_msg: Option<String>,

    url_input: String,
    is_fetching_playlist: bool,
    playlist: Option<PlaylistData>,
    search_query: String,

    options: DownloadOptions,
    blacklist_path: Option<PathBuf>,
    blacklist_ids: HashSet<String>,

    is_downloading: bool,
    cancel_flag: Arc<AtomicBool>,
    current_download_total: usize,

    status_banner: Option<(bool, String)>,
    logs: Vec<String>,
    show_logs: bool,
    log_panel_width: f32,
    show_advanced: bool,
}

impl YtmDownloaderApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        let (thumb_req_tx, thumb_req_rx) = mpsc::channel::<(String, String)>();
        let shared_thumb_rx = Arc::new(Mutex::new(thumb_req_rx));

        for _ in 0..THUMB_WORKERS {
            let worker_rx = Arc::clone(&shared_thumb_rx);
            let worker_tx = tx.clone();
            let worker_ctx = cc.egui_ctx.clone();
            thread::spawn(move || loop {
                let job = {
                    let Ok(guard) = worker_rx.lock() else {
                        break;
                    };
                    guard.recv()
                };
                let Ok((id, url)) = job else {
                    break;
                };
                let image = fetch_thumbnail_image(&url);
                let _ = worker_tx.send(AppEvent::ThumbnailLoaded { id, image });
                worker_ctx.request_repaint();
            });
        }

        let app = Self {
            tx: tx.clone(),
            rx,
            thumb_req_tx,
            thumbnails: HashMap::new(),
            tools: ToolPaths::default(),
            is_detecting_tools: true,
            is_installing_tools: false,
            tool_status_msg: Some("yt-dlp 및 ffmpeg 확인 중...".to_string()),
            url_input: load_last_downloaded_url().unwrap_or_default(),
            is_fetching_playlist: false,
            playlist: None,
            search_query: String::new(),
            options: DownloadOptions {
                format: OutputFormat::Mp3,
                mp3_quality: 0,
                mp4_quality: Mp4Quality::Best,
                output_base_dir: default_downloads_dir(),
                create_playlist_subfolder: true,
                embed_thumbnail: true,
                add_metadata: true,
                use_android_fallback: false,
                cookies_path: None,
                concurrency: 2,
            },
            blacklist_path: None,
            blacklist_ids: HashSet::new(),
            is_downloading: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            current_download_total: 0,
            status_banner: None,
            logs: Vec::new(),
            show_logs: false,
            log_panel_width: 360.0,
            show_advanced: false,
        };

        app.spawn_detect_tools(cc.egui_ctx.clone());
        app
    }

    fn spawn_detect_tools(&self, ctx: egui::Context) {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let detected = detect_tools();
            let _ = tx.send(AppEvent::ToolsDetected(detected));
            ctx.request_repaint();
        });
    }

    fn spawn_install_tools(&mut self, ctx: egui::Context, force_update: bool) {
        if self.is_installing_tools || self.is_downloading {
            return;
        }
        self.is_installing_tools = true;
        self.tool_status_msg = Some("도구 설치/업데이트 준비 중...".to_string());
        self.status_banner = None;

        let need_yt = force_update || self.tools.yt_dlp.is_none();
        let need_ff = force_update || self.tools.ffmpeg.is_none();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let result = (|| -> Result<ToolPaths, String> {
                if need_yt {
                    let tx_cb = tx.clone();
                    let ctx_cb = ctx.clone();
                    install_yt_dlp(move |msg| {
                        let _ = tx_cb.send(AppEvent::ToolInstallProgress(msg));
                        ctx_cb.request_repaint();
                    })?;
                }
                if need_ff {
                    let tx_cb = tx.clone();
                    let ctx_cb = ctx.clone();
                    install_ffmpeg(move |msg| {
                        let _ = tx_cb.send(AppEvent::ToolInstallProgress(msg));
                        ctx_cb.request_repaint();
                    })?;
                }
                Ok(detect_tools())
            })();

            let _ = tx.send(AppEvent::ToolInstallFinished(result));
            ctx.request_repaint();
        });
    }

    fn spawn_fetch_playlist(&mut self, ctx: egui::Context) {
        if self.is_fetching_playlist || self.is_downloading {
            return;
        }
        let trimmed_url = self.url_input.trim().to_string();
        if !is_youtube_playlist_url(&trimmed_url) {
            self.status_banner = Some((
                true,
                "유효한 YouTube / YouTube Music 플레이리스트 URL을 입력하세요. (list= 파라미터 필요)"
                    .to_string(),
            ));
            return;
        }

        let Some(runner) = self.tools.yt_dlp.clone() else {
            self.status_banner = Some((
                true,
                "yt-dlp가 설치되어 있지 않습니다. 상단의 '누락 도구 자동 설치' 버튼을 먼저 눌러주세요."
                    .to_string(),
            ));
            return;
        };

        self.is_fetching_playlist = true;
        self.status_banner = Some((false, "플레이리스트 정보를 불러오는 중...".to_string()));
        self.append_log(format!("플레이리스트 조회 시작: {trimmed_url}"));

        let use_android = self.options.use_android_fallback;
        let cookies = self.options.cookies_path.clone();
        let js_runtime = self.tools.js_runtime.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let res = fetch_playlist(
                &runner,
                &trimmed_url,
                use_android,
                cookies.as_deref(),
                js_runtime.as_ref(),
            );
            let _ = tx.send(AppEvent::PlaylistLoaded(res));
            ctx.request_repaint();
        });
    }

    fn start_download(&mut self, ctx: egui::Context) {
        if self.is_downloading || self.is_fetching_playlist || self.is_installing_tools {
            return;
        }

        let Some(ref mut pl) = self.playlist else {
            return;
        };

        if self.tools.yt_dlp.is_none() {
            self.status_banner = Some((
                true,
                "yt-dlp를 찾을 수 없습니다. 도구를 먼저 설치해주세요.".to_string(),
            ));
            return;
        }

        if self.options.format == OutputFormat::Mp3 && self.tools.ffmpeg.is_none() {
            self.status_banner = Some((
                true,
                "MP3 변환에는 ffmpeg가 필요합니다. 상단의 '누락 도구 자동 설치'를 실행해주세요."
                    .to_string(),
            ));
            return;
        }

        let mut selected_tracks: Vec<TrackItem> = Vec::new();
        for track in &mut pl.tracks {
            if track.selected {
                track.status = TrackStatus::Pending;
                selected_tracks.push(track.clone());
            }
        }

        if selected_tracks.is_empty() {
            self.status_banner = Some((true, "다운로드할 항목을 1개 이상 선택해주세요.".to_string()));
            return;
        }

        let _ = save_last_downloaded_url(&pl.url);

        let final_out = resolve_output_dir(
            &self.options.output_base_dir,
            Some(&pl.title),
            self.options.create_playlist_subfolder,
        );

        self.is_downloading = true;
        self.cancel_flag.store(false, Ordering::Relaxed);
        self.current_download_total = selected_tracks.len();
        self.status_banner = Some((
            false,
            format!("다운로드 진행 중... (총 {}곡)", self.current_download_total),
        ));

        let options = self.options.clone();
        let tools = self.tools.clone();
        let cancel = self.cancel_flag.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            run_download_batch(selected_tracks, final_out, options, tools, cancel, tx, ctx);
        });
    }

    fn apply_blacklist_to_playlist(&mut self) {
        if self.blacklist_ids.is_empty() {
            return;
        }
        if let Some(ref mut pl) = self.playlist {
            let mut excluded_count = 0usize;
            for track in &mut pl.tracks {
                if !track.id.is_empty() && self.blacklist_ids.contains(&track.id) && track.selected
                {
                    track.selected = false;
                    excluded_count += 1;
                }
            }
            if excluded_count > 0 {
                self.append_log(format!(
                    "블랙리스트에 의해 {excluded_count}개 항목이 선택 해제되었습니다."
                ));
            }
        }
    }

    fn append_log(&mut self, line: String) {
        self.logs.push(line);
        if self.logs.len() > MAX_LOG_LINES {
            let overflow = self.logs.len() - MAX_LOG_LINES;
            self.logs.drain(0..overflow);
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                AppEvent::ToolsDetected(detected) => {
                    self.tools = detected;
                    self.is_detecting_tools = false;
                    self.tool_status_msg = None;
                }
                AppEvent::ToolInstallProgress(msg) => {
                    self.tool_status_msg = Some(msg.clone());
                    self.append_log(msg);
                }
                AppEvent::ToolInstallFinished(Ok(detected)) => {
                    self.tools = detected;
                    self.is_installing_tools = false;
                    self.tool_status_msg = Some("도구 설치 및 확인 완료".to_string());
                    self.status_banner =
                        Some((false, "yt-dlp / ffmpeg 준비가 완료되었습니다.".to_string()));
                }
                AppEvent::ToolInstallFinished(Err(err)) => {
                    self.is_installing_tools = false;
                    self.tool_status_msg = Some(format!("설치 실패: {err}"));
                    self.status_banner = Some((true, err.clone()));
                    self.append_log(format!("[ERROR] {err}"));
                }
                AppEvent::PlaylistLoaded(Ok(pl)) => {
                    let total = pl.tracks.len();
                    let title = pl.title.clone();
                    // Clear previous failed thumbnail states so a reload can retry them.
                    self.thumbnails
                        .retain(|_, state| matches!(state, ThumbnailState::Loaded(_)));
                    self.playlist = Some(pl);
                    self.is_fetching_playlist = false;
                    self.apply_blacklist_to_playlist();
                    self.status_banner = Some((
                        false,
                        format!("'{title}' 불러오기 완료 (총 {total}개 항목)"),
                    ));
                    self.append_log(format!("플레이리스트 로드 완료: '{title}' ({total}곡)"));
                }
                AppEvent::PlaylistLoaded(Err(err)) => {
                    self.is_fetching_playlist = false;
                    self.status_banner = Some((true, err.clone()));
                    self.append_log(format!("[ERROR] {err}"));
                }
                AppEvent::ThumbnailLoaded { id, image } => {
                    if let Some(color_img) = image {
                        let tex = ctx.load_texture(
                            format!("thumb_{id}"),
                            color_img,
                            egui::TextureOptions::LINEAR,
                        );
                        self.thumbnails.insert(id, ThumbnailState::Loaded(tex));
                    } else {
                        self.thumbnails.insert(id, ThumbnailState::Failed);
                    }
                }
                AppEvent::TrackStatusUpdated { index, status } => {
                    if let Some(ref mut pl) = self.playlist {
                        if let Some(track) = pl.tracks.iter_mut().find(|t| t.index == index) {
                            track.status = status;
                        }
                    }
                }
                AppEvent::LogLine(line) => {
                    self.append_log(line);
                }
                AppEvent::DownloadBatchFinished {
                    succeeded,
                    failed,
                    cancelled,
                } => {
                    self.is_downloading = false;
                    let summary = if cancelled {
                        format!("다운로드 취소됨 (성공 {succeeded}개, 실패/중단 {failed}개)")
                    } else if failed > 0 {
                        format!("다운로드 완료: 성공 {succeeded}개, 실패 {failed}개")
                    } else {
                        format!("모든 다운로드가 완료되었습니다! (총 {succeeded}개 성공)")
                    };
                    self.status_banner = Some((failed > 0 && !cancelled, summary.clone()));
                    self.append_log(summary);
                }
            }
        }
    }

    fn current_final_output_dir(&self) -> PathBuf {
        let title = self.playlist.as_ref().map(|p| p.title.as_str());
        resolve_output_dir(
            &self.options.output_base_dir,
            title,
            self.options.create_playlist_subfolder,
        )
    }

    fn open_output_folder(&mut self) {
        let target = self.current_final_output_dir();
        let to_open = if target.exists() {
            target
        } else if self.options.output_base_dir.exists() {
            self.options.output_base_dir.clone()
        } else if let Err(e) = fs::create_dir_all(&self.options.output_base_dir) {
            self.status_banner = Some((true, format!("폴더 열기/생성 실패: {e}")));
            return;
        } else {
            self.options.output_base_dir.clone()
        };

        #[cfg(windows)]
        {
            if let Err(e) = Command::new("explorer").arg(&to_open).spawn() {
                self.status_banner = Some((true, format!("탐색기 실행 실패: {e}")));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = to_open;
        }
    }

    fn render_tool_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("YouTube Playlist Downloader").heading().strong());
            ui.add_space(6.0);

            match (&self.tools.yt_dlp, &self.tools.yt_dlp_version) {
                (Some(runner), Some(ver)) => {
                    status_chip(
                        ui,
                        &format!("yt-dlp {ver}"),
                        egui::Color32::from_rgb(35, 134, 54),
                    )
                    .on_hover_text(runner.display_text());
                }
                _ => {
                    status_chip(ui, "yt-dlp 미설치", egui::Color32::from_rgb(200, 60, 60));
                }
            }

            match (&self.tools.ffmpeg, &self.tools.ffmpeg_version) {
                (Some(path), Some(ver)) => {
                    status_chip(ui, "ffmpeg 준비됨", egui::Color32::from_rgb(35, 134, 54))
                        .on_hover_text(format!("{}\n{}", path.display(), ver));
                }
                _ => {
                    status_chip(ui, "ffmpeg 미설치", egui::Color32::from_rgb(195, 130, 30));
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let busy =
                    self.is_installing_tools || self.is_downloading || self.is_detecting_tools;
                let missing_any = self.tools.yt_dlp.is_none() || self.tools.ffmpeg.is_none();
                let install_label = if missing_any {
                    "누락 도구 자동 설치"
                } else {
                    "도구 업데이트"
                };

                if ui
                    .add_enabled(!busy, egui::Button::new(install_label))
                    .clicked()
                {
                    self.spawn_install_tools(ctx.clone(), !missing_any);
                }

                if ui.add_enabled(!busy, egui::Button::new("재탐색")).clicked() {
                    self.is_detecting_tools = true;
                    self.spawn_detect_tools(ctx.clone());
                }
            });
        });

        if let Some(ref msg) = self.tool_status_msg {
            ui.add_space(2.0);
            ui.label(egui::RichText::new(msg).small().weak());
        }
    }

    fn render_controls_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let locked = self.is_downloading || self.is_fetching_playlist;

        // Card 1: 플레이리스트 URL 입력
        section_card_frame(ui).show(ui, |ui| {
            ui.horizontal(|ui| {
                left_aligned_label(
                    ui,
                    112.0,
                    24.0,
                    egui::RichText::new("플레이리스트 URL").strong(),
                    false,
                );
                let btn_w = 96.0;
                let edit_width = (ui.available_width() - btn_w - 10.0).max(200.0);
                let resp = ui.add_enabled(
                    !locked,
                    egui::TextEdit::singleline(&mut self.url_input)
                        .desired_width(edit_width)
                        .hint_text("https://www.youtube.com/playlist?list=... 또는 https://music.youtube.com/playlist?list=..."),
                );
                let enter_pressed =
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                let fetch_label = if self.is_fetching_playlist {
                    "불러오는 중..."
                } else {
                    "불러오기"
                };
                let fetch_clicked = ui
                    .add_enabled(
                        !locked && !self.url_input.trim().is_empty(),
                        accent_button(fetch_label).min_size(egui::vec2(btn_w, 26.0)),
                    )
                    .clicked();

                if enter_pressed || fetch_clicked {
                    self.spawn_fetch_playlist(ctx.clone());
                }
            });
        });

        ui.add_space(6.0);

        // Card 2: 형식/품질, 출력 폴더, 고급 옵션
        section_card_frame(ui).show(ui, |ui| {
            // Sub-row 1: 저장 형식 & 품질
            ui.horizontal_wrapped(|ui| {
                left_aligned_label(
                    ui,
                    112.0,
                    22.0,
                    egui::RichText::new("저장 형식 / 품질").strong(),
                    false,
                );
                ui.add_enabled_ui(!locked, |ui| {
                    ui.radio_value(
                        &mut self.options.format,
                        OutputFormat::Mp3,
                        OutputFormat::Mp3.label(),
                    );
                    ui.radio_value(
                        &mut self.options.format,
                        OutputFormat::Mp4,
                        OutputFormat::Mp4.label(),
                    );

                    ui.separator();

                    match self.options.format {
                        OutputFormat::Mp3 => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new("MP3 음질:").extend());
                                egui::ComboBox::from_id_salt("mp3_quality_combo")
                                    .selected_text(mp3_quality_label(self.options.mp3_quality))
                                    .show_ui(ui, |ui| {
                                        for q in 0..=9 {
                                            ui.selectable_value(
                                                &mut self.options.mp3_quality,
                                                q,
                                                mp3_quality_label(q),
                                            );
                                        }
                                    });
                            });
                        }
                        OutputFormat::Mp4 => {
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new("MP4 화질:").extend());
                                egui::ComboBox::from_id_salt("mp4_quality_combo")
                                    .selected_text(self.options.mp4_quality.label())
                                    .show_ui(ui, |ui| {
                                        for preset in Mp4Quality::ALL {
                                            ui.selectable_value(
                                                &mut self.options.mp4_quality,
                                                preset,
                                                preset.label(),
                                            );
                                        }
                                    });
                            });
                        }
                    }

                    ui.horizontal(|ui| {
                        ui.separator();
                        ui.add(egui::Label::new("동시 다운로드:").extend());
                        egui::ComboBox::from_id_salt("concurrency_combo")
                            .width(64.0)
                            .selected_text(format!("{}개", self.options.concurrency))
                            .show_ui(ui, |ui| {
                                for n in 1..=6usize {
                                    ui.selectable_value(
                                        &mut self.options.concurrency,
                                        n,
                                        format!("{n}개"),
                                    );
                                }
                            });
                    });
                });
            });

            ui.add(egui::Separator::default().spacing(8.0));

            // Sub-row 2: 출력 폴더
            ui.horizontal(|ui| {
                left_aligned_label(
                    ui,
                    112.0,
                    22.0,
                    egui::RichText::new("출력 폴더").strong(),
                    false,
                );

                let actions_w = 278.0;
                let path_w = (ui.available_width() - actions_w).max(140.0);
                let base_str = self.options.output_base_dir.display().to_string();
                left_aligned_label(
                    ui,
                    path_w,
                    22.0,
                    egui::RichText::new(&base_str).monospace(),
                    true,
                )
                .on_hover_text(&base_str);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("폴더 열기").clicked() {
                        self.open_output_folder();
                    }

                    if ui
                        .add_enabled(!locked, egui::Button::new("다운로드 폴더로 초기화"))
                        .clicked()
                    {
                        self.options.output_base_dir = default_downloads_dir();
                    }

                    if ui
                        .add_enabled(!locked, egui::Button::new("폴더 선택..."))
                        .clicked()
                    {
                        if let Some(picked) = rfd::FileDialog::new()
                            .set_directory(&self.options.output_base_dir)
                            .pick_folder()
                        {
                            self.options.output_base_dir = picked;
                        }
                    }
                });
            });

            ui.add_space(2.0);

            // Sub-row 3: 하위 폴더 옵션 & 실제 저장 경로 미리보기 + 고급 옵션 토글
            ui.horizontal(|ui| {
                ui.add_space(112.0);
                ui.add_enabled(
                    !locked,
                    egui::Checkbox::new(
                        &mut self.options.create_playlist_subfolder,
                        "플레이리스트 이름 하위 폴더 생성",
                    ),
                );
                ui.separator();
                let resolved = self.current_final_output_dir();
                let preview = if self.playlist.is_none() && self.options.create_playlist_subfolder {
                    format!("{}\\<플레이리스트_이름>", resolved.display())
                } else {
                    resolved.display().to_string()
                };
                let preview_w = (ui.available_width() - 105.0).max(120.0);
                left_aligned_label(
                    ui,
                    preview_w,
                    20.0,
                    egui::RichText::new(format!("저장 경로: {preview}")).small().weak(),
                    true,
                )
                .on_hover_text(&preview);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle_text = if self.show_advanced {
                        "▼ 고급 옵션"
                    } else {
                        "▶ 고급 옵션"
                    };
                    if ui.selectable_label(self.show_advanced, toggle_text).clicked() {
                        self.show_advanced = !self.show_advanced;
                    }
                });
            });

            if self.show_advanced {
                ui.add(egui::Separator::default().spacing(8.0));
                ui.add_enabled_ui(!locked, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(112.0);
                        ui.checkbox(&mut self.options.embed_thumbnail, "썸네일 임베드");
                        ui.checkbox(&mut self.options.add_metadata, "메타데이터 추가");
                        ui.checkbox(
                            &mut self.options.use_android_fallback,
                            "Android 클라이언트 fallback (403 우회)",
                        );
                    });

                    ui.horizontal(|ui| {
                        ui.add_space(112.0);
                        ui.label("쿠키 파일:");
                        let cookie_label = self
                            .options
                            .cookies_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "사용 안 함".to_string());
                        ui.label(egui::RichText::new(cookie_label).small());
                        if ui.button("쿠키 선택...").clicked() {
                            if let Some(file) = rfd::FileDialog::new()
                                .add_filter("Cookies txt", &["txt"])
                                .pick_file()
                            {
                                self.options.cookies_path = Some(file);
                            }
                        }
                        if self.options.cookies_path.is_some() && ui.button("해제").clicked() {
                            self.options.cookies_path = None;
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.add_space(112.0);
                        ui.label("블랙리스트:");
                        let bl_label = match &self.blacklist_path {
                            Some(p) => {
                                format!("{} ({}개 ID)", p.display(), self.blacklist_ids.len())
                            }
                            None => "사용 안 함".to_string(),
                        };
                        ui.label(egui::RichText::new(bl_label).small());
                        if ui.button("블랙리스트 불러오기...").clicked() {
                            if let Some(file) = rfd::FileDialog::new()
                                .add_filter("Blacklist txt", &["txt"])
                                .pick_file()
                            {
                                match fs::read_to_string(&file) {
                                    Ok(content) => {
                                        self.blacklist_ids = parse_blacklist_content(&content);
                                        self.blacklist_path = Some(file);
                                        self.apply_blacklist_to_playlist();
                                    }
                                    Err(e) => {
                                        self.status_banner = Some((
                                            true,
                                            format!("블랙리스트 읽기 실패: {e}"),
                                        ));
                                    }
                                }
                            }
                        }
                        if self.blacklist_path.is_some() && ui.button("초기화").clicked() {
                            self.blacklist_path = None;
                            self.blacklist_ids.clear();
                        }
                    });
                });
            }
        });
    }

    fn render_playlist_section(&mut self, ui: &mut egui::Ui) {
        let Some(ref mut pl) = self.playlist else {
            ui.centered_and_justified(|ui| {
                ui.label(
                    egui::RichText::new(
                        "YouTube / YouTube Music 플레이리스트 URL을 입력하고 '불러오기'를 누르세요.\n불러온 후 각 곡의 썸네일과 정보를 확인하고 다운로드할 항목을 선택할 수 있습니다.",
                    )
                    .weak(),
                );
            });
            return;
        };

        let total_count = pl.tracks.len();
        let selected_count = pl.tracks.iter().filter(|t| t.selected).count();
        let selected_duration: f64 = pl
            .tracks
            .iter()
            .filter(|t| t.selected)
            .filter_map(|t| t.duration_seconds)
            .sum();
        let is_downloading = self.is_downloading;

        // 목록 상단 도구 모음 카드
        section_card_frame(ui).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(&pl.title).strong().size(15.0))
                    .on_hover_text(format!("폴더명: {}\n{}", pl.sanitized_title, pl.url));
                ui.separator();
                if selected_duration > 0.0 {
                    ui.label(format!(
                        "선택됨: {selected_count} / {total_count} 곡 (총 {})",
                        format_duration(Some(selected_duration))
                    ));
                } else {
                    ui.label(format!("선택됨: {selected_count} / {total_count} 곡"));
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(!is_downloading, |ui| {
                        if ui.button("선택 반전").clicked() {
                            for t in &mut pl.tracks {
                                t.selected = !t.selected;
                            }
                        }
                        if ui.button("전체 해제").clicked() {
                            for t in &mut pl.tracks {
                                t.selected = false;
                            }
                        }
                        if ui.button("전체 선택").clicked() {
                            for t in &mut pl.tracks {
                                t.selected = true;
                            }
                        }
                    });

                    ui.separator();

                    if !self.search_query.is_empty() && ui.button("×").clicked() {
                        self.search_query.clear();
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width(170.0)
                            .hint_text("제목/채널 검색..."),
                    );
                });
            });
        });

        ui.add_space(6.0);

        let query_lower = self.search_query.trim().to_ascii_lowercase();
        let filtered_indices: Vec<usize> = pl
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| {
                if query_lower.is_empty() {
                    return true;
                }
                track.title.to_ascii_lowercase().contains(&query_lower)
                    || track.title.to_lowercase().contains(&query_lower)
                    || track.uploader.to_ascii_lowercase().contains(&query_lower)
                    || track.uploader.to_lowercase().contains(&query_lower)
            })
            .map(|(i, _)| i)
            .collect();

        if filtered_indices.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(egui::RichText::new("검색 조건과 일치하는 항목이 없습니다.").weak());
            });
            return;
        }

        let mut pending_thumb_requests: Vec<(String, String)> = Vec::new();
        let dark_mode = ui.visuals().dark_mode;
        let row_total_h = ROW_CARD_HEIGHT + ROW_CARD_SPACING;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, row_total_h, filtered_indices.len(), |ui, row_range| {
                for row_pos in row_range {
                    let track_idx = filtered_indices[row_pos];
                    let track = &mut pl.tracks[track_idx];

                    let thumb_key = if !track.id.is_empty() {
                        track.id.clone()
                    } else {
                        format!("idx_{}", track.index)
                    };

                    if let Some(ref thumb_url) = track.thumbnail_url {
                        if !self.thumbnails.contains_key(&thumb_key) {
                            pending_thumb_requests.push((thumb_key.clone(), thumb_url.clone()));
                        }
                    }

                    let (card_bg, border_color) = row_card_colors(dark_mode, track.selected);
                    let full_row_w = ui.available_width();
                    let row_frame = egui::Frame::none()
                        .fill(card_bg)
                        .stroke(egui::Stroke::new(1.0_f32, border_color))
                        .rounding(egui::Rounding::same(6.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 6.0));

                    row_frame.show(ui, |ui| {
                        let inner_w = (full_row_w - 20.0).max(400.0);
                        ui.set_min_width(inner_w);
                        ui.set_max_width(inner_w);
                        ui.set_min_height(ROW_CARD_HEIGHT - 12.0);
                        ui.set_max_height(ROW_CARD_HEIGHT - 12.0);

                        let left_w = 58.0;
                        let thumb_w = 96.0;
                        let right_w = 136.0;
                        let gaps = ui.spacing().item_spacing.x * 3.0;
                        let mid_w = (inner_w - left_w - thumb_w - right_w - gaps).max(120.0);

                        ui.horizontal(|ui| {
                            // Col 1: Checkbox + #index
                            ui.allocate_ui_with_layout(
                                egui::vec2(left_w, 54.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_min_width(left_w);
                                    ui.set_max_width(left_w);
                                    ui.add_enabled(
                                        !is_downloading,
                                        egui::Checkbox::new(&mut track.selected, ""),
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("#{}", track.index))
                                            .small()
                                            .weak()
                                            .monospace(),
                                    );
                                },
                            );

                            // Col 2: 16:9 Thumbnail
                            ui.allocate_ui_with_layout(
                                egui::vec2(thumb_w, 54.0),
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    ui.set_min_width(thumb_w);
                                    ui.set_max_width(thumb_w);
                                    match self.thumbnails.get(&thumb_key) {
                                        Some(ThumbnailState::Loaded(tex)) => {
                                            ui.add(
                                                egui::Image::new(tex)
                                                    .fit_to_exact_size(egui::vec2(96.0, 54.0))
                                                    .rounding(egui::Rounding::same(4.0)),
                                            );
                                        }
                                        Some(ThumbnailState::Loading) => {
                                            render_thumb_placeholder(ui, dark_mode, "로딩...");
                                        }
                                        _ => {
                                            render_thumb_placeholder(ui, dark_mode, "NO IMG");
                                        }
                                    }
                                },
                            );

                            // Col 3: Strictly bounded dynamic 2-line title + channel
                            ui.allocate_ui_with_layout(
                                egui::vec2(mid_w, 54.0),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.set_min_width(mid_w);
                                    ui.set_max_width(mid_w);
                                    ui.add_space(4.0);

                                    let mut title_rt =
                                        egui::RichText::new(&track.title).strong().size(13.5);
                                    if !track.selected {
                                        title_rt = title_rt.weak();
                                    }
                                    ui.add(egui::Label::new(title_rt).truncate())
                                        .on_hover_text(format!("{}\n{}", track.title, track.webpage_url));

                                    ui.add_space(4.0);

                                    let channel_text = if track.uploader.is_empty() {
                                        "채널 정보 없음".to_string()
                                    } else {
                                        track.uploader.clone()
                                    };
                                    let sub_line = if track.id.is_empty() {
                                        channel_text
                                    } else {
                                        format!("{channel_text}  [{}]", track.id)
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(sub_line).small().weak(),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            // Col 4: Fixed right-aligned status pill + duration
                            ui.allocate_ui_with_layout(
                                egui::vec2(right_w, 54.0),
                                egui::Layout::top_down(egui::Align::RIGHT),
                                |ui| {
                                    ui.set_min_width(right_w);
                                    ui.set_max_width(right_w);
                                    ui.add_space(4.0);

                                    match &track.status {
                                        TrackStatus::Pending => {
                                            if track.selected {
                                                status_chip(
                                                    ui,
                                                    "대기",
                                                    egui::Color32::from_rgb(100, 110, 125),
                                                );
                                            } else {
                                                status_chip(
                                                    ui,
                                                    "제외됨",
                                                    egui::Color32::from_rgb(140, 140, 145),
                                                );
                                            }
                                        }
                                        TrackStatus::Downloading(pct) => {
                                            status_chip(
                                                ui,
                                                &format!("진행 {pct:.1}%"),
                                                egui::Color32::from_rgb(25, 118, 210),
                                            );
                                        }
                                        TrackStatus::Done => {
                                            status_chip(
                                                ui,
                                                "완료",
                                                egui::Color32::from_rgb(35, 134, 54),
                                            );
                                        }
                                        TrackStatus::Failed(reason) => {
                                            status_chip(
                                                ui,
                                                "실패",
                                                egui::Color32::from_rgb(200, 60, 60),
                                            )
                                            .on_hover_text(reason);
                                        }
                                    }

                                    ui.add_space(5.0);
                                    ui.label(
                                        egui::RichText::new(format!("⏱ {}", track.duration_text))
                                            .small()
                                            .monospace()
                                            .weak(),
                                    );
                                },
                            );
                        });
                    });
                    ui.add_space(ROW_CARD_SPACING);
                }
            });

        for (id, url) in pending_thumb_requests {
            self.thumbnails.insert(id.clone(), ThumbnailState::Loading);
            let _ = self.thumb_req_tx.send((id, url));
        }
    }

    fn render_bottom_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let selected_count = self
            .playlist
            .as_ref()
            .map(|p| p.tracks.iter().filter(|t| t.selected).count())
            .unwrap_or(0);

        let (finished_count, active_fraction) = if let Some(ref pl) = self.playlist {
            let done_or_failed = pl
                .tracks
                .iter()
                .filter(|t| {
                    t.selected && matches!(t.status, TrackStatus::Done | TrackStatus::Failed(_))
                })
                .count();
            let active: f32 = pl
                .tracks
                .iter()
                .filter_map(|t| match t.status {
                    TrackStatus::Downloading(pct) if t.selected => {
                        Some((pct / 100.0).clamp(0.0, 1.0))
                    }
                    _ => None,
                })
                .sum();
            (done_or_failed, active)
        } else {
            (0, 0.0)
        };

        if self.is_downloading && self.current_download_total > 0 {
            let overall = ((finished_count as f32 + active_fraction)
                / self.current_download_total as f32)
                .clamp(0.0, 1.0);
            ui.add(
                egui::ProgressBar::new(overall)
                    .text(format!(
                        "전체 진행률: {finished_count} / {} ({:.0}%)",
                        self.current_download_total,
                        overall * 100.0
                    ))
                    .animate(true),
            );
            ui.add_space(4.0);
        }

        ui.horizontal(|ui| {
            if self.is_downloading {
                let stop_btn = egui::Button::new(
                    egui::RichText::new("다운로드 중지").color(egui::Color32::WHITE),
                )
                .fill(egui::Color32::from_rgb(200, 55, 55))
                .min_size(egui::vec2(150.0, 30.0));
                if ui.add(stop_btn).clicked() {
                    self.cancel_flag.store(true, Ordering::Relaxed);
                    self.status_banner = Some((
                        false,
                        "중지 요청 중... 현재 작업 정리 중입니다.".to_string(),
                    ));
                }
            } else {
                let can_start = !self.is_fetching_playlist
                    && !self.is_installing_tools
                    && selected_count > 0
                    && self.tools.yt_dlp.is_some()
                    && (self.options.format != OutputFormat::Mp3 || self.tools.ffmpeg.is_some());

                let btn_text = format!(
                    "선택 항목 {} 다운로드 ({selected_count}개)",
                    match self.options.format {
                        OutputFormat::Mp3 => "MP3",
                        OutputFormat::Mp4 => "MP4",
                    }
                );
                let resp = ui.add_enabled(
                    can_start,
                    accent_button(&btn_text).min_size(egui::vec2(210.0, 30.0)),
                );
                if resp.clicked() {
                    self.start_download(ctx.clone());
                } else if !can_start && selected_count > 0 {
                    if self.tools.yt_dlp.is_none() {
                        resp.on_disabled_hover_text("yt-dlp가 설치되어 있지 않습니다.");
                    } else if self.options.format == OutputFormat::Mp3
                        && self.tools.ffmpeg.is_none()
                    {
                        resp.on_disabled_hover_text("MP3 변환을 위해 ffmpeg 설치가 필요합니다.");
                    }
                }
            }

            if let Some((is_err, ref msg)) = self.status_banner {
                ui.separator();
                let color = if is_err {
                    egui::Color32::from_rgb(215, 65, 65)
                } else {
                    egui::Color32::from_rgb(35, 134, 54)
                };
                let banner_w = (ui.available_width() - 105.0).max(100.0);
                left_aligned_label(
                    ui,
                    banner_w,
                    22.0,
                    egui::RichText::new(msg).color(color),
                    true,
                )
                .on_hover_text(msg);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.show_logs {
                    "로그 숨기기"
                } else {
                    "로그 보기"
                };
                if ui.selectable_label(self.show_logs, label).clicked() {
                    self.toggle_logs(ctx);
                }
            });
        });
    }

    fn toggle_logs(&mut self, ctx: &egui::Context) {
        self.show_logs = !self.show_logs;
        let (inner_rect, maximized) = ctx.input(|i| {
            (
                i.viewport().inner_rect,
                i.viewport().maximized.unwrap_or(false),
            )
        });
        if !maximized {
            if let Some(rect) = inner_rect {
                let target_w = if self.show_logs {
                    rect.width() + self.log_panel_width
                } else {
                    (rect.width() - self.log_panel_width).max(860.0)
                };
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    target_w,
                    rect.height(),
                )));
            }
        }
    }

    fn render_log_contents(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("실행 로그").strong().size(15.0));
            ui.label(
                egui::RichText::new(format!("({}줄)", self.logs.len()))
                    .small()
                    .weak(),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("×").on_hover_text("로그 닫기").clicked() {
                    self.toggle_logs(ctx);
                }
                if ui
                    .add_enabled(!self.logs.is_empty(), egui::Button::new("로그 지우기"))
                    .clicked()
                {
                    self.logs.clear();
                }
                if ui
                    .add_enabled(!self.logs.is_empty(), egui::Button::new("전체 복사"))
                    .clicked()
                {
                    ctx.copy_text(self.logs.join("\n"));
                    self.status_banner = Some((
                        false,
                        format!("실행 로그 {}줄을 클립보드에 복사했습니다.", self.logs.len()),
                    ));
                }
            });
        });
        ui.add_space(4.0);

        let log_box_fill = if ui.visuals().dark_mode {
            egui::Color32::from_rgb(24, 26, 31)
        } else {
            egui::Color32::WHITE
        };
        let log_box_stroke = if ui.visuals().dark_mode {
            egui::Color32::from_rgb(58, 63, 74)
        } else {
            egui::Color32::from_rgb(180, 188, 200)
        };

        egui::Frame::none()
            .fill(log_box_fill)
            .stroke(egui::Stroke::new(1.0_f32, log_box_stroke))
            .rounding(egui::Rounding::same(6.0))
            .inner_margin(egui::Margin::symmetric(8.0, 6.0))
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.logs {
                            ui.label(egui::RichText::new(line).monospace().small());
                        }
                    });
            });
    }
}

impl eframe::App for YtmDownloaderApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events(ctx);

        if self.show_logs {
            let max_log_w = (ctx.screen_rect().width() * 0.55).max(320.0);
            let panel_resp = egui::SidePanel::right("log_side_panel")
                .resizable(true)
                .default_width(self.log_panel_width)
                .min_width(220.0)
                .max_width(max_log_w)
                .frame(
                    egui::Frame::side_top_panel(ctx.style().as_ref())
                        .inner_margin(egui::Margin::symmetric(12.0, 10.0)),
                )
                .show(ctx, |ui| {
                    self.render_log_contents(ui, ctx);
                });
            if self.show_logs {
                self.log_panel_width = panel_resp.response.rect.width().clamp(220.0, 900.0);
            }
        }

        egui::TopBottomPanel::top("top_panel")
            .frame(
                egui::Frame::side_top_panel(ctx.style().as_ref())
                    .inner_margin(egui::Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                self.render_tool_bar(ui, ctx);
                ui.add_space(8.0);
                self.render_controls_section(ui, ctx);
            });

        egui::TopBottomPanel::bottom("bottom_panel")
            .frame(
                egui::Frame::side_top_panel(ctx.style().as_ref())
                    .inner_margin(egui::Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                self.render_bottom_bar(ui, ctx);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(ctx.style().as_ref())
                    .inner_margin(egui::Margin::symmetric(12.0, 10.0)),
            )
            .show(ctx, |ui| {
                self.render_playlist_section(ui);
            });
    }
}

fn left_aligned_label(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    text: impl Into<egui::WidgetText>,
    truncate: bool,
) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            let mut label = egui::Label::new(text);
            if truncate {
                label = label.truncate();
            }
            ui.add(label)
        },
    )
    .inner
}

fn section_card_frame(ui: &egui::Ui) -> egui::Frame {
    let dark = ui.visuals().dark_mode;
    let fill = if dark {
        egui::Color32::from_rgb(36, 39, 46)
    } else {
        egui::Color32::from_rgb(246, 248, 251)
    };
    let stroke = if dark {
        egui::Color32::from_rgb(58, 63, 74)
    } else {
        egui::Color32::from_rgb(214, 220, 229)
    };
    egui::Frame::none()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, stroke))
        .rounding(egui::Rounding::same(8.0))
        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
}

fn row_card_colors(dark: bool, selected: bool) -> (egui::Color32, egui::Color32) {
    if dark {
        let bg = if selected {
            egui::Color32::from_rgb(34, 38, 45)
        } else {
            egui::Color32::from_rgb(26, 28, 33)
        };
        let border = if selected {
            egui::Color32::from_rgb(55, 62, 74)
        } else {
            egui::Color32::from_rgb(40, 44, 52)
        };
        (bg, border)
    } else {
        let bg = if selected {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_rgb(242, 244, 247)
        };
        let border = if selected {
            egui::Color32::from_rgb(218, 224, 232)
        } else {
            egui::Color32::from_rgb(228, 231, 236)
        };
        (bg, border)
    }
}

fn render_thumb_placeholder(ui: &mut egui::Ui, dark: bool, text: &str) {
    let fill = if dark {
        egui::Color32::from_rgb(45, 49, 58)
    } else {
        egui::Color32::from_rgb(226, 231, 238)
    };
    let (rect, _) = ui.allocate_exact_size(egui::vec2(96.0, 54.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, egui::Rounding::same(4.0), fill);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(11.0),
        ui.visuals().weak_text_color(),
    );
}

fn status_chip(ui: &mut egui::Ui, label: &str, bg: egui::Color32) -> egui::Response {
    egui::Frame::none()
        .fill(bg)
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::symmetric(8.0, 2.0))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .color(egui::Color32::WHITE)
                    .small()
                    .strong(),
            );
        })
        .response
}

fn accent_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(egui::Color32::WHITE).strong())
        .fill(egui::Color32::from_rgb(25, 118, 210))
}

fn mp3_quality_label(q: u8) -> &'static str {
    match q {
        0 => "0 (최고 VBR)",
        1 => "1 (매우 높음)",
        2 => "2 (고음질)",
        3 => "3 (높음)",
        4 => "4 (중상)",
        5 => "5 (표준)",
        6 => "6 (중하)",
        7 => "7 (낮음)",
        8 => "8 (저용량)",
        _ => "9 (최소 용량)",
    }
}
