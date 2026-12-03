//! Top status/connection bar and bottom event-log bar.

use crate::config::{AppConfig, ThemeMode};
use crate::ui::{draw_status_dot, format_bytes, UiPalette};
use crate::{ConnectionState, MqttApp};
use eframe::egui::{self, Color32, RichText, ScrollArea};

impl MqttApp {
    pub(crate) fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_bar")
            .exact_size(46.0)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let btn = ui.button("   Profiles");
                    let tri_center = egui::pos2(btn.rect.left() + 12.0, btn.rect.center().y);
                    let tri_color = ui.style().interact(&btn).text_color();
                    let dx = if self.show_profile_sidebar { -3.5 } else { 3.5 };
                    let pts = vec![
                        egui::pos2(tri_center.x + dx, tri_center.y),
                        egui::pos2(tri_center.x - dx, tri_center.y - 4.0),
                        egui::pos2(tri_center.x - dx, tri_center.y + 4.0),
                    ];
                    ui.painter().add(egui::Shape::convex_polygon(
                        pts,
                        tri_color,
                        egui::Stroke::NONE,
                    ));
                    if btn.clicked() {
                        self.show_profile_sidebar = !self.show_profile_sidebar;
                    }

                    ui.separator();

                    let current_name = self.current_profile().name.clone();
                    egui::ComboBox::from_id_salt("profile_select")
                        .selected_text(RichText::new(current_name).strong())
                        .width(185.0)
                        .show_ui(ui, |ui| {
                            for idx in 0..self.config.profiles.len() {
                                let label = format!(
                                    "{} ({}:{})",
                                    self.config.profiles[idx].name,
                                    self.config.profiles[idx].host,
                                    self.config.profiles[idx].port
                                );
                                if ui
                                    .selectable_value(
                                        &mut self.config.selected_profile_idx,
                                        idx,
                                        label,
                                    )
                                    .changed()
                                {
                                    self.active_version = self.config.profiles[idx].version;
                                }
                            }
                        });

                    let pal = UiPalette::from_ui(ui);
                    let ver_label = self.current_profile().version.short_badge();
                    ui.label(
                        RichText::new(ver_label)
                            .color(pal.accent_blue)
                            .strong(),
                    );

                    if self.current_profile().tls.enabled {
                        ui.label(
                            RichText::new("TLS")
                                .color(pal.accent_green)
                                .strong(),
                        );
                    }

                    match self.conn_state {
                        ConnectionState::Disconnected => {
                            let btn = egui::Button::new(
                                RichText::new("Connect")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(Color32::from_rgb(38, 132, 72));
                            if ui.add(btn).clicked() {
                                self.connect_selected_profile();
                            }
                        }
                        ConnectionState::Connecting => {
                            let btn = egui::Button::new(
                                RichText::new("Cancel")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(Color32::from_rgb(180, 120, 30));
                            if ui.add(btn).clicked() {
                                self.disconnect();
                            }
                        }
                        ConnectionState::Connected => {
                            let btn = egui::Button::new(
                                RichText::new("Disconnect")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(Color32::from_rgb(185, 50, 50));
                            if ui.add(btn).clicked() {
                                self.disconnect();
                            }
                        }
                    }

                    let (status_txt, status_col) = match self.conn_state {
                        ConnectionState::Disconnected => ("Disconnected", pal.text_muted),
                        ConnectionState::Connecting => ("Connecting...", pal.accent_amber),
                        ConnectionState::Connected => ("Connected", pal.accent_green),
                    };
                    draw_status_dot(ui, 4.5, status_col);
                    ui.label(RichText::new(status_txt).color(status_col).strong());

                    ui.separator();

                    let mpm = self.tree.messages_per_minute();
                    ui.label(format!(
                        "Topics: {}  |  Rx: {} ({})  |  {:.0} msg/min",
                        self.tree.total_unique_topics,
                        self.tree.total_messages_received,
                        format_bytes(self.tree.total_bytes_received),
                        mpm,
                    ));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut theme_changed = false;
                        egui::ComboBox::from_id_salt("theme_mode_select")
                            .selected_text(format!("Theme: {}", self.config.theme.label()))
                            .width(108.0)
                            .show_ui(ui, |ui| {
                                for mode in [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light] {
                                    if ui
                                        .selectable_value(&mut self.config.theme, mode, mode.label())
                                        .changed()
                                    {
                                        theme_changed = true;
                                    }
                                }
                            });
                        if theme_changed {
                            self.apply_theme(ui.ctx());
                            self.inspector_cache = None;
                            let _ = self.config.save_to_file(&AppConfig::default_config_path());
                        }

                        if ui
                            .button("+ Sample Data")
                            .on_hover_text(
                                "Inject sample traffic across multiple root topics to preview root-topic distribution, throughput graph, and payload decoders",
                            )
                            .clicked()
                        {
                            self.inject_sample_traffic();
                        }
                    });
                });
            });
    }

    pub(crate) fn render_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let panel_id = if self.show_logs {
            "bottom_status_bar_open"
        } else {
            "bottom_status_bar_closed"
        };
        let mut panel = egui::Panel::bottom(panel_id);
        if self.show_logs {
            panel = panel
                .resizable(true)
                .default_size(160.0)
                .min_size(70.0)
                .max_size(480.0);
        } else {
            panel = panel.resizable(false);
        }

        panel.show(ui, |ui| {
            let pal = UiPalette::from_ui(ui);
            ui.horizontal(|ui| {
                let toggle_txt = if self.show_logs {
                    "Hide Event Log"
                } else {
                    "Event Log"
                };
                if ui.small_button(toggle_txt).clicked() {
                    self.show_logs = !self.show_logs;
                }
                ui.separator();
                if let Some(latest) = self.logs.front() {
                    ui.label(
                        RichText::new(latest)
                            .monospace()
                            .size(11.5)
                            .color(pal.text_secondary),
                    );
                }
            });

            if self.show_logs {
                ui.separator();
                ScrollArea::vertical()
                    .max_height(ui.available_height())
                    .auto_shrink([false, false])
                    .id_salt("event_log_scroll")
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        for line in &self.logs {
                            let color = if line.contains("ERROR") || line.contains("rejected") {
                                pal.accent_red
                            } else if line.contains("Connected") {
                                pal.accent_green
                            } else {
                                pal.text_secondary
                            };
                            ui.label(RichText::new(line).monospace().size(11.5).color(color));
                        }
                    });
            }
        });
    }
}
