//! egui view layer. Each submodule implements its slice of the interface
//! as rendering methods on `MqttApp` (defined in `main.rs`).

mod charts;
mod chrome;
mod inspector;
mod publish;
mod sidebar;
mod tree_view;
pub(crate) mod update_dialog;

use crate::protocol::MqttVersion;
use eframe::egui::{self, Color32, Ui};

/// Theme-aware high-contrast color palette for both Dark and Light modes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UiPalette {
    pub dark: bool,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent_blue: Color32,
    pub accent_green: Color32,
    pub accent_amber: Color32,
    pub accent_red: Color32,
    pub selected_text: Color32,
    pub card_bg: Color32,
    pub code_bg: Color32,
    pub code_border: Color32,
    pub hover_bg: Color32,
    pub row_even: Color32,
    pub row_odd: Color32,
    pub bar_track: Color32,
    pub grid_line: Color32,
    pub diff_del_fg: Color32,
    pub diff_del_bg: Color32,
    pub diff_add_fg: Color32,
    pub diff_add_bg: Color32,
    pub json_key: Color32,
    pub json_string: Color32,
    pub json_number: Color32,
    pub json_bool: Color32,
    pub json_punct: Color32,
    pub chart_line: Color32,
    pub chart_bar: Color32,
    pub chart_dot: Color32,
}

impl UiPalette {
    pub(crate) fn from_ui(ui: &Ui) -> Self {
        Self::for_theme(ui.visuals().dark_mode)
    }

    pub(crate) fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                text_primary: Color32::from_rgb(228, 234, 244),
                text_secondary: Color32::from_rgb(185, 194, 208),
                text_muted: Color32::from_rgb(138, 148, 166),
                accent_blue: Color32::from_rgb(130, 200, 255),
                accent_green: Color32::from_rgb(100, 230, 140),
                accent_amber: Color32::from_rgb(245, 185, 75),
                accent_red: Color32::from_rgb(255, 110, 110),
                selected_text: Color32::from_rgb(255, 225, 110),
                card_bg: Color32::from_rgb(26, 32, 44),
                code_bg: Color32::from_rgb(15, 18, 24),
                code_border: Color32::from_rgb(45, 55, 70),
                hover_bg: Color32::from_rgb(42, 48, 62),
                row_even: Color32::from_rgb(28, 34, 46),
                row_odd: Color32::from_rgb(19, 23, 31),
                bar_track: Color32::from_rgb(24, 28, 38),
                grid_line: Color32::from_rgb(24, 30, 40),
                diff_del_fg: Color32::from_rgb(255, 130, 130),
                diff_del_bg: Color32::from_rgba_unmultiplied(90, 25, 25, 90),
                diff_add_fg: Color32::from_rgb(125, 245, 150),
                diff_add_bg: Color32::from_rgba_unmultiplied(25, 85, 40, 90),
                json_key: Color32::from_rgb(130, 200, 255),
                json_string: Color32::from_rgb(165, 230, 155),
                json_number: Color32::from_rgb(245, 175, 110),
                json_bool: Color32::from_rgb(235, 210, 120),
                json_punct: Color32::from_rgb(190, 195, 205),
                chart_line: Color32::from_rgb(80, 215, 255),
                chart_bar: Color32::from_rgba_unmultiplied(45, 195, 145, 175),
                chart_dot: Color32::from_rgb(130, 235, 170),
            }
        } else {
            Self {
                dark: false,
                text_primary: Color32::from_rgb(18, 22, 30),
                text_secondary: Color32::from_rgb(45, 54, 68),
                text_muted: Color32::from_rgb(82, 92, 108),
                accent_blue: Color32::from_rgb(12, 90, 175),
                accent_green: Color32::from_rgb(16, 122, 54),
                accent_amber: Color32::from_rgb(168, 96, 8),
                accent_red: Color32::from_rgb(190, 32, 32),
                selected_text: Color32::from_rgb(148, 74, 0),
                card_bg: Color32::from_rgb(233, 238, 246),
                code_bg: Color32::from_rgb(248, 250, 253),
                code_border: Color32::from_rgb(185, 194, 208),
                hover_bg: Color32::from_rgb(214, 222, 234),
                row_even: Color32::from_rgb(236, 240, 247),
                row_odd: Color32::from_rgb(247, 249, 252),
                bar_track: Color32::from_rgb(222, 228, 238),
                grid_line: Color32::from_rgb(212, 219, 230),
                diff_del_fg: Color32::from_rgb(165, 22, 22),
                diff_del_bg: Color32::from_rgba_unmultiplied(255, 214, 214, 210),
                diff_add_fg: Color32::from_rgb(14, 114, 46),
                diff_add_bg: Color32::from_rgba_unmultiplied(212, 245, 220, 210),
                json_key: Color32::from_rgb(12, 86, 168),
                json_string: Color32::from_rgb(18, 118, 48),
                json_number: Color32::from_rgb(176, 82, 10),
                json_bool: Color32::from_rgb(138, 86, 0),
                json_punct: Color32::from_rgb(60, 70, 86),
                chart_line: Color32::from_rgb(12, 112, 196),
                chart_bar: Color32::from_rgba_unmultiplied(22, 148, 96, 190),
                chart_dot: Color32::from_rgb(16, 128, 64),
            }
        }
    }
}

impl MqttVersion {
    pub(crate) fn short_badge(&self) -> &'static str {
        match self {
            MqttVersion::V31 => "v3.1",
            MqttVersion::V311 => "v3.1.1",
            MqttVersion::V5 => "v5.0",
        }
    }
}

pub(crate) fn format_bytes(b: u64) -> String {
    if b < 1024 {
        format!("{} B", b)
    } else if b < 1024 * 1024 {
        format!("{:.1} KiB", b as f64 / 1024.0)
    } else {
        format!("{:.2} MiB", b as f64 / (1024.0 * 1024.0))
    }
}

/// Paint a crisp anti-aliased status dot without relying on Unicode font glyphs.
pub(crate) fn draw_status_dot(ui: &mut Ui, radius: f32, color: Color32) {
    let side = (radius * 2.0 + 4.0).max(10.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
}
