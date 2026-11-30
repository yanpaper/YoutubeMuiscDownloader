use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use url::Url;

use crate::models::{PlaylistData, TrackItem, TrackStatus};

/// Returns true only for HTTP(S) YouTube URLs containing a non-empty `list` query parameter.
pub fn is_youtube_playlist_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };

    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }

    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    let allowed_host = matches!(
        host_lower.as_str(),
        "youtube.com" | "www.youtube.com" | "music.youtube.com" | "m.youtube.com" | "youtu.be"
    );
    if !allowed_host {
        return false;
    }

    parsed
        .query_pairs()
        .any(|(k, v)| k == "list" && !v.trim().is_empty())
}

/// Sanitizes a playlist title into a Windows-safe directory name.
pub fn sanitize_folder_name(name: &str) -> String {
    if name.trim().is_empty() {
        return "Unknown_Playlist".to_string();
    }

    let mut cleaned = String::with_capacity(name.len());
    for ch in name.chars() {
        if (ch as u32) < 0x20 {
            continue;
        }
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let mut trimmed = cleaned.trim_matches(|c| c == ' ' || c == '.').to_string();
    if trimmed.is_empty() {
        return "Unknown_Playlist".to_string();
    }

    let base = trimmed
        .split('.')
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == ' ' || c == '.')
        .to_ascii_uppercase();

    let is_reserved = matches!(
        base.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        trimmed.insert(0, '_');
    }

    while trimmed.len() > 200 {
        trimmed.pop();
    }
    let final_name = trimmed.trim_matches(|c| c == ' ' || c == '.').to_string();

    if final_name.is_empty() {
        "Unknown_Playlist".to_string()
    } else {
        final_name
    }
}

/// Returns the user's System Downloads directory, falling back to `~/Downloads` or `./downloads`.
pub fn default_downloads_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("./downloads"))
}

/// Resolves the final output directory, optionally appending a sanitized playlist subfolder.
pub fn resolve_output_dir(
    base_dir: &Path,
    playlist_title: Option<&str>,
    create_subfolder: bool,
) -> PathBuf {
    if create_subfolder {
        if let Some(title) = playlist_title {
            return base_dir.join(sanitize_folder_name(title));
        }
    }
    base_dir.to_path_buf()
}

/// Formats optional duration in seconds as `HH:MM:SS` or `MM:SS`.
pub fn format_duration(seconds: Option<f64>) -> String {
    let Some(secs) = seconds else {
        return "--:--".to_string();
    };
    if !secs.is_finite() || secs < 0.0 {
        return "--:--".to_string();
    }
    let total = secs.round() as u64;
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let rem_secs = total % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{rem_secs:02}")
    } else {
        format!("{mins:02}:{rem_secs:02}")
    }
}

/// Parses `yt-dlp --flat-playlist --dump-single-json` output into `PlaylistData`.
pub fn parse_playlist_json(raw_json: &str, source_url: &str) -> Result<PlaylistData, String> {
    let root: Value = serde_json::from_str(raw_json)
        .map_err(|e| format!("플레이리스트 JSON 파싱 실패: {e}"))?;

    let raw_title = root
        .get("title")
        .and_then(|v| v.as_str())
        .or_else(|| root.get("playlist_title").and_then(|v| v.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unknown_Playlist")
        .to_string();

    let sanitized_title = sanitize_folder_name(&raw_title);

    let entries = root
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "플레이리스트 항목(entries)을 찾을 수 없습니다.".to_string())?;

    let mut tracks = Vec::new();
    for entry in entries {
        if entry.is_null() {
            continue;
        }

        let id = entry
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        let title = entry
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();

        // Skip completely empty entries that carry neither ID nor title
        if id.is_empty() && title.is_empty() {
            continue;
        }

        let uploader = entry
            .get("uploader")
            .and_then(|v| v.as_str())
            .or_else(|| entry.get("channel").and_then(|v| v.as_str()))
            .unwrap_or("")
            .trim()
            .to_string();

        let duration_seconds = entry.get("duration").and_then(|v| v.as_f64());
        let duration_text = entry
            .get("duration_string")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format_duration(duration_seconds));

        let raw_entry_url = entry
            .get("webpage_url")
            .and_then(|v| v.as_str())
            .or_else(|| entry.get("url").and_then(|v| v.as_str()))
            .unwrap_or("")
            .trim();

        let webpage_url = if raw_entry_url.starts_with("http://")
            || raw_entry_url.starts_with("https://")
        {
            raw_entry_url.to_string()
        } else if !id.is_empty() {
            format!("https://www.youtube.com/watch?v={id}")
        } else if !raw_entry_url.is_empty() && is_valid_video_id(raw_entry_url) {
            format!("https://www.youtube.com/watch?v={raw_entry_url}")
        } else {
            continue;
        };

        let display_title = if title.is_empty() {
            if !id.is_empty() {
                id.clone()
            } else {
                "제목 없음".to_string()
            }
        } else {
            title
        };

        let display_id = if id.is_empty() {
            extract_video_id_from_line(&webpage_url).unwrap_or_default()
        } else {
            id
        };

        let thumbnail_url = extract_thumbnail_url(entry, &display_id);

        let index = tracks.len() + 1;
        tracks.push(TrackItem {
            index,
            id: display_id,
            title: display_title,
            uploader,
            duration_seconds,
            duration_text,
            webpage_url,
            thumbnail_url,
            selected: true,
            status: TrackStatus::Pending,
        });
    }

    Ok(PlaylistData {
        title: raw_title,
        sanitized_title,
        url: source_url.to_string(),
        tracks,
    })
}

fn extract_thumbnail_url(entry: &Value, video_id: &str) -> Option<String> {
    if let Some(arr) = entry.get("thumbnails").and_then(|v| v.as_array()) {
        // Prefer a medium-sized thumbnail (160..=480 px width) to keep memory and bandwidth small.
        let preferred = arr
            .iter()
            .filter_map(|item| {
                let url = item.get("url").and_then(|u| u.as_str())?.trim();
                if url.is_empty() {
                    return None;
                }
                let width = item.get("width").and_then(|w| w.as_u64()).unwrap_or(0);
                Some((url, width))
            })
            .filter(|(_, w)| (160..=480).contains(w))
            .min_by_key(|(_, w)| *w)
            .map(|(url, _)| url.to_string());

        if preferred.is_some() {
            return preferred;
        }

        if let Some(fallback) = arr
            .iter()
            .rev()
            .filter_map(|item| item.get("url").and_then(|u| u.as_str()))
            .map(str::trim)
            .find(|u| !u.is_empty())
        {
            return Some(fallback.to_string());
        }
    }

    if let Some(single) = entry
        .get("thumbnail")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        return Some(single.to_string());
    }

    if !video_id.is_empty() {
        return Some(format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"));
    }

    None
}

fn is_valid_video_id(candidate: &str) -> bool {
    candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Extracts an 11-character YouTube video ID from a blacklist line (raw ID or URL).
pub fn extract_video_id_from_line(line: &str) -> Option<String> {
    let trimmed = line.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    if is_valid_video_id(trimmed) {
        return Some(trimmed.to_string());
    }

    // Try parsing as URL (prepend https:// if scheme is omitted)
    let candidate_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.contains("youtube.com/") || trimmed.contains("youtu.be/") {
        format!("https://{trimmed}")
    } else {
        return None;
    };

    let parsed = Url::parse(&candidate_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();

    if host == "youtu.be" || host.ends_with(".youtu.be") {
        let seg = parsed.path_segments()?.next()?;
        if is_valid_video_id(seg) {
            return Some(seg.to_string());
        }
        return None;
    }

    if host == "youtube.com" || host.ends_with(".youtube.com") {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && is_valid_video_id(v.as_ref()) {
                return Some(v.into_owned());
            }
        }

        let segments: Vec<&str> = parsed.path_segments()?.collect();
        if segments.len() >= 2 && matches!(segments[0], "shorts" | "embed" | "live") {
            let candidate = segments[1];
            if is_valid_video_id(candidate) {
                return Some(candidate.to_string());
            }
        }
    }

    None
}

/// Parses a blacklist text file content into a set of YouTube video IDs.
pub fn parse_blacklist_content(content: &str) -> HashSet<String> {
    content
        .lines()
        .filter_map(extract_video_id_from_line)
        .collect()
}

/// Extracts completion percentage (`0.0..=100.0`) from a yt-dlp `[download]  45.2%` line.
pub fn parse_download_progress(line: &str) -> Option<f32> {
    let trimmed = line.trim();
    if !trimmed.starts_with("[download]") {
        return None;
    }
    let rest = trimmed.strip_prefix("[download]")?.trim();
    let pct_idx = rest.find('%')?;
    let before_pct = rest[..pct_idx].trim();
    let num_token = before_pct.split_whitespace().last()?;
    let val: f32 = num_token.parse().ok()?;
    if val.is_finite() {
        Some(val.clamp(0.0, 100.0))
    } else {
        None
    }
}

/// Returns `<exe_dir>\ytm-downloader-gui.ini` (portable mode), falling back to `%LOCALAPPDATA%\ytm-downloader-gui\ytm-downloader-gui.ini`.
pub fn app_config_file_path() -> PathBuf {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(dir) = exe_path.parent() {
            return dir.join("ytm-downloader-gui.ini");
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ytm-downloader-gui")
        .join("ytm-downloader-gui.ini")
}

/// Loads `last_downloaded_url` from an INI file, ignoring blank lines, comments, and sections.
pub fn load_last_url_from_ini(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for raw_line in raw.lines() {
        let line = raw_line.trim_start_matches('\u{feff}').trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim().eq_ignore_ascii_case("last_downloaded_url") {
                let val = value.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Saves `last_downloaded_url` into an INI file under `[general]`.
pub fn save_last_url_to_ini(path: &Path, url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("설정 디렉터리 생성 실패 ({}): {e}", parent.display()))?;
    }
    let content = format!("[general]\nlast_downloaded_url={trimmed}\n");
    std::fs::write(path, content)
        .map_err(|e| format!("설정 파일 저장 실패 ({}): {e}", path.display()))
}

/// Loads the last downloaded playlist URL from `ytm-downloader-gui.ini`.
pub fn load_last_downloaded_url() -> Option<String> {
    load_last_url_from_ini(&app_config_file_path())
}

/// Saves the last downloaded playlist URL to `ytm-downloader-gui.ini`.
pub fn save_last_downloaded_url(url: &str) -> Result<(), String> {
    save_last_url_to_ini(&app_config_file_path(), url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_youtube_playlist_urls() {
        assert!(is_youtube_playlist_url(
            "https://www.youtube.com/playlist?list=PL123"
        ));
        assert!(is_youtube_playlist_url(
            "https://music.youtube.com/playlist?list=PL123&si=abc"
        ));
        assert!(is_youtube_playlist_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&list=PL123"
        ));
        assert!(is_youtube_playlist_url(
            "https://youtu.be/dQw4w9WgXcQ?list=PL123"
        ));

        assert!(!is_youtube_playlist_url(
            "https://example.com/?next=youtube.com&list=PL123"
        ));
        assert!(!is_youtube_playlist_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!is_youtube_playlist_url(
            "ftp://www.youtube.com/playlist?list=PL123"
        ));
        assert!(!is_youtube_playlist_url(
            "https://www.youtube.com/playlist?list="
        ));
    }

    #[test]
    fn sanitizes_windows_folder_names() {
        assert_eq!(sanitize_folder_name("My: Best/Playlist*?"), "My_ Best_Playlist__");
        assert_eq!(sanitize_folder_name("CON"), "_CON");
        assert_eq!(sanitize_folder_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_folder_name("com3"), "_com3");
        assert_eq!(sanitize_folder_name("  ...My Music...  "), "My Music");
        assert_eq!(sanitize_folder_name("   ...   "), "Unknown_Playlist");
        assert_eq!(sanitize_folder_name("A\x01\x1FB"), "AB");

        let long = "가".repeat(100);
        let sanitized = sanitize_folder_name(&long);
        assert!(sanitized.len() <= 200);
        assert!(!sanitized.is_empty());
    }

    #[test]
    fn resolves_output_dir_with_and_without_subfolder() {
        let base = Path::new("C:\\Users\\Test\\Downloads");
        assert_eq!(
            resolve_output_dir(base, Some("Best: Hits"), true),
            PathBuf::from("C:\\Users\\Test\\Downloads").join("Best_ Hits")
        );
        assert_eq!(
            resolve_output_dir(base, Some("Best: Hits"), false),
            PathBuf::from("C:\\Users\\Test\\Downloads")
        );
        assert_eq!(
            resolve_output_dir(base, None, true),
            PathBuf::from("C:\\Users\\Test\\Downloads")
        );
    }

    #[test]
    fn parses_playlist_json_including_unavailable_and_short_ids() {
        let sample = r#"{
            "title": "My / Favorites",
            "entries": [
                null,
                {"id": "dQw4w9WgXcQ", "title": "Song One", "uploader": "Artist A", "duration": 213.0, "url": "dQw4w9WgXcQ", "thumbnails": [{"url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/default.jpg", "width": 120}, {"url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg", "width": 320}]},
                {"id": "jMKPYg0uhCI", "title": "Song Two", "channel": "Artist B", "duration_string": "04:05", "webpage_url": "https://www.youtube.com/watch?v=jMKPYg0uhCI"},
                {"id": "", "title": ""}
            ]
        }"#;

        let parsed = parse_playlist_json(sample, "https://www.youtube.com/playlist?list=PL1").unwrap();
        assert_eq!(parsed.title, "My / Favorites");
        assert_eq!(parsed.sanitized_title, "My _ Favorites");
        assert_eq!(parsed.tracks.len(), 2);

        assert_eq!(parsed.tracks[0].index, 1);
        assert_eq!(parsed.tracks[0].id, "dQw4w9WgXcQ");
        assert_eq!(parsed.tracks[0].title, "Song One");
        assert_eq!(parsed.tracks[0].uploader, "Artist A");
        assert_eq!(parsed.tracks[0].duration_text, "03:33");
        assert_eq!(
            parsed.tracks[0].webpage_url,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            parsed.tracks[0].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg")
        );
        assert!(parsed.tracks[0].selected);

        assert_eq!(parsed.tracks[1].index, 2);
        assert_eq!(parsed.tracks[1].duration_text, "04:05");
        assert_eq!(
            parsed.tracks[1].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/jMKPYg0uhCI/mqdefault.jpg")
        );
    }

    #[test]
    fn extracts_video_ids_from_various_formats() {
        assert_eq!(
            extract_video_id_from_line("dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10s"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=PL1"),
            Some("dQw4w9WgXcQ".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://youtu.be/jMKPYg0uhCI?si=zcLsvBMTtCTaecbM"),
            Some("jMKPYg0uhCI".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://www.youtube.com/shorts/abcdefghijk"),
            Some("abcdefghijk".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://www.youtube.com/embed/abcdefghijk"),
            Some("abcdefghijk".to_string())
        );
        assert_eq!(
            extract_video_id_from_line("https://www.youtube.com/live/abcdefghijk?feature=share"),
            Some("abcdefghijk".to_string())
        );
        assert_eq!(extract_video_id_from_line("# comment"), None);
        assert_eq!(extract_video_id_from_line("   "), None);
        assert_eq!(extract_video_id_from_line("not-a-valid-id"), None);
    }

    #[test]
    fn parses_download_progress_lines() {
        assert_eq!(
            parse_download_progress("[download]  45.2% of ~ 12.34MiB at  1.23MiB/s ETA 00:05"),
            Some(45.2)
        );
        assert_eq!(
            parse_download_progress("[download] 100% of 5.10MiB in 00:02"),
            Some(100.0)
        );
        assert_eq!(parse_download_progress("[ExtractAudio] Destination: a.mp3"), None);
    }

    #[test]
    fn saves_and_loads_last_downloaded_url_ini() {
        let dir = std::env::temp_dir().join(format!(
            "ytm_dl_ini_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let ini_path = dir.join("ytm-downloader-gui.ini");

        assert_eq!(load_last_url_from_ini(&ini_path), None);

        save_last_url_to_ini(&ini_path, "   ").unwrap();
        assert_eq!(load_last_url_from_ini(&ini_path), None);

        let sample = "https://music.youtube.com/playlist?list=PLtest123&si=abc";
        save_last_url_to_ini(&ini_path, &format!("  {sample}  ")).unwrap();
        assert_eq!(
            load_last_url_from_ini(&ini_path),
            Some(sample.to_string())
        );

        std::fs::write(
            &ini_path,
            "\u{feff}; comment\n# another comment\n[general]\nlast_downloaded_url = https://www.youtube.com/playlist?list=PL999 \n",
        )
        .unwrap();
        assert_eq!(
            load_last_url_from_ini(&ini_path),
            Some("https://www.youtube.com/playlist?list=PL999".to_string())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn portable_ini_path_uses_exe_directory() {
        let exe_dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        assert_eq!(
            app_config_file_path(),
            exe_dir.join("ytm-downloader-gui.ini")
        );
    }
}
