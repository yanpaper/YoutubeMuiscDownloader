use std::path::PathBuf;

use eframe::egui;

/// Output container / audio format selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Mp3,
    Mp4,
}

impl OutputFormat {
    pub fn label(self) -> &'static str {
        match self {
            OutputFormat::Mp3 => "MP3 (오디오)",
            OutputFormat::Mp4 => "MP4 (비디오)",
        }
    }
}

/// Video quality preset when downloading MP4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mp4Quality {
    Best,
    P1080,
    P720,
    P480,
}

impl Mp4Quality {
    pub const ALL: [Mp4Quality; 4] = [
        Mp4Quality::Best,
        Mp4Quality::P1080,
        Mp4Quality::P720,
        Mp4Quality::P480,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Mp4Quality::Best => "최고 화질 (Best)",
            Mp4Quality::P1080 => "1080p 이하",
            Mp4Quality::P720 => "720p 이하",
            Mp4Quality::P480 => "480p 이하",
        }
    }

    pub fn format_selector(self) -> &'static str {
        match self {
            Mp4Quality::Best => "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/bv*+ba/b",
            Mp4Quality::P1080 => "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/b[height<=1080][ext=mp4]/bv*[height<=1080]+ba/b[height<=1080]",
            Mp4Quality::P720 => "bv*[height<=720][ext=mp4]+ba[ext=m4a]/b[height<=720][ext=mp4]/bv*[height<=720]+ba/b[height<=720]",
            Mp4Quality::P480 => "bv*[height<=480][ext=mp4]+ba[ext=m4a]/b[height<=480][ext=mp4]/bv*[height<=480]+ba/b[height<=480]",
        }
    }
}

/// Per-track download execution state.
#[derive(Debug, Clone, PartialEq)]
pub enum TrackStatus {
    Pending,
    Downloading(f32),
    Done,
    Failed(String),
}

/// Single track entry inside a loaded playlist.
#[derive(Debug, Clone)]
pub struct TrackItem {
    pub index: usize,
    pub id: String,
    pub title: String,
    pub uploader: String,
    pub duration_seconds: Option<f64>,
    pub duration_text: String,
    pub webpage_url: String,
    pub thumbnail_url: Option<String>,
    pub selected: bool,
    pub status: TrackStatus,
}

/// Parsed playlist metadata and track list.
#[derive(Debug, Clone)]
pub struct PlaylistData {
    pub title: String,
    pub sanitized_title: String,
    pub url: String,
    pub tracks: Vec<TrackItem>,
}

/// User-configured download options.
#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub format: OutputFormat,
    pub mp3_quality: u8,
    pub mp4_quality: Mp4Quality,
    pub output_base_dir: PathBuf,
    pub create_playlist_subfolder: bool,
    pub embed_thumbnail: bool,
    pub add_metadata: bool,
    pub use_android_fallback: bool,
    pub cookies_path: Option<PathBuf>,
    pub concurrency: usize,
}

/// How `yt-dlp` is invoked on the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YtDlpRunner {
    Binary(PathBuf),
    PythonModule(PathBuf),
}

impl YtDlpRunner {
    pub fn display_text(&self) -> String {
        match self {
            YtDlpRunner::Binary(p) => p.display().to_string(),
            YtDlpRunner::PythonModule(py) => format!("{} -m yt_dlp", py.display()),
        }
    }
}

/// Discovered external tools (`yt-dlp`, `ffmpeg`, and optional JS runtime).
#[derive(Debug, Clone, Default)]
pub struct ToolPaths {
    pub yt_dlp: Option<YtDlpRunner>,
    pub yt_dlp_version: Option<String>,
    pub ffmpeg: Option<PathBuf>,
    pub ffmpeg_version: Option<String>,
    pub js_runtime: Option<(String, PathBuf)>,
}

/// Events sent from background worker threads to the GUI thread.
#[derive(Debug, Clone)]
pub enum AppEvent {
    ToolsDetected(ToolPaths),
    ToolInstallProgress(String),
    ToolInstallFinished(Result<ToolPaths, String>),
    PlaylistLoaded(Result<PlaylistData, String>),
    ThumbnailLoaded {
        id: String,
        image: Option<egui::ColorImage>,
    },
    TrackStatusUpdated {
        index: usize,
        status: TrackStatus,
    },
    LogLine(String),
    DownloadBatchFinished {
        succeeded: usize,
        failed: usize,
        cancelled: bool,
    },
}
