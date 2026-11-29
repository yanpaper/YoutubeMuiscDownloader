#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod models;
mod tools;
mod util;
mod ytdlp;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use eframe::egui;

use crate::app::YtmDownloaderApp;

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app.png");

fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn configure_fonts_and_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidate_fonts = [
        ("korean_malgun", r"C:\Windows\Fonts\malgun.ttf"),
        ("korean_gulim", r"C:\Windows\Fonts\gulim.ttc"),
        ("japanese_yugothic", r"C:\Windows\Fonts\YuGothM.ttc"),
        ("japanese_meiryo", r"C:\Windows\Fonts\meiryo.ttc"),
        ("japanese_msgothic", r"C:\Windows\Fonts\msgothic.ttc"),
        ("windows_symbol", r"C:\Windows\Fonts\seguisym.ttf"),
    ];

    let mut loaded_names: Vec<String> = Vec::new();
    let mut has_korean = false;
    let mut has_japanese = false;

    for (font_name, font_path) in candidate_fonts {
        if font_name.starts_with("korean_") && has_korean {
            continue;
        }
        if font_name.starts_with("japanese_") && has_japanese {
            continue;
        }
        if Path::new(font_path).is_file() {
            if let Ok(bytes) = fs::read(font_path) {
                let name = font_name.to_string();
                fonts
                    .font_data
                    .insert(name.clone(), egui::FontData::from_owned(bytes));
                loaded_names.push(name);
                if font_name.starts_with("korean_") {
                    has_korean = true;
                } else if font_name.starts_with("japanese_") {
                    has_japanese = true;
                }
            }
        }
    }

    if !loaded_names.is_empty() {
        let prop = fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default();
        for (idx, name) in loaded_names.iter().enumerate() {
            prop.insert(idx, name.clone());
        }

        let mono = fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default();
        for name in &loaded_names {
            mono.push(name.clone());
        }
    }

    ctx.set_fonts(fonts);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.visuals.widgets.inactive.rounding = egui::Rounding::same(5.0);
    style.visuals.widgets.hovered.rounding = egui::Rounding::same(5.0);
    style.visuals.widgets.active.rounding = egui::Rounding::same(5.0);
    style.visuals.widgets.noninteractive.rounding = egui::Rounding::same(6.0);
    ctx.set_style(style);
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("YouTube Playlist Downloader")
        .with_inner_size([1080.0, 780.0])
        .with_min_inner_size([860.0, 600.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "YouTube Playlist Downloader",
        native_options,
        Box::new(|cc| {
            configure_fonts_and_style(&cc.egui_ctx);
            Ok(Box::new(YtmDownloaderApp::new(cc)))
        }),
    )
}
