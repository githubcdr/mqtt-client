//! First-run auto-update consent dialog and update available/installer modal.

use crate::config::AppConfig;
use crate::ui::format_bytes;
use crate::updater::{self, InstallOutcome, UpdateInfo, CURRENT_VERSION};
use crate::MqttApp;
use eframe::egui::{self, Align2, Color32, RichText, ScrollArea};

#[derive(Debug, Clone)]
pub(crate) enum UpdateState {
    Idle,
    Checking,
    Available(UpdateInfo),
    Downloading {
        info: UpdateInfo,
        downloaded: u64,
        total: Option<u64>,
    },
    Installing(UpdateInfo),
    ReadyToRestart {
        info: UpdateInfo,
        outcome: InstallOutcome,
    },
    Error {
        info: UpdateInfo,
        message: String,
    },
}

impl MqttApp {
    pub(crate) fn render_update_dialogs(&mut self, ctx: &egui::Context) {
        if !self.config.auto_update_prompted {
            self.render_auto_update_consent_dialog(ctx);
            return;
        }

        if self.show_update_dialog {
            self.render_update_available_dialog(ctx);
        }
    }

    fn render_auto_update_consent_dialog(&mut self, ctx: &egui::Context) {
        let mut confirmed = false;

        egui::Window::new("Automatic Updates")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .min_width(430.0)
            .max_width(430.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(
                    "MQTT Explorer RS can check GitHub Releases once on startup for newer versions.",
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "When an update is found, a dialog will show the release changes and let you choose whether to install it.",
                    )
                    .color(Color32::from_rgb(175, 185, 200)),
                );
                ui.add_space(12.0);

                ui.checkbox(
                    &mut self.config.auto_update_enabled,
                    RichText::new("Enable automatic update checks on startup").strong(),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "You can change this anytime in the Connection Profiles sidebar.",
                    )
                    .size(11.5)
                    .color(Color32::from_rgb(140, 150, 168)),
                );

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(6.0);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let btn = egui::Button::new(
                        RichText::new("Continue").color(Color32::WHITE).strong(),
                    )
                    .fill(Color32::from_rgb(35, 118, 210));
                    if ui.add(btn).clicked() {
                        confirmed = true;
                    }
                });
            });

        if confirmed {
            self.config.auto_update_prompted = true;
            let _ = self.config.save_to_file(&AppConfig::default_config_path());
            if self.config.auto_update_enabled {
                self.start_startup_update_check();
            } else {
                self.log("Automatic update checks disabled.");
            }
        }
    }

    fn render_update_available_dialog(&mut self, ctx: &egui::Context) {
        let info = match &self.update_state {
            UpdateState::Available(info)
            | UpdateState::Downloading { info, .. }
            | UpdateState::Installing(info)
            | UpdateState::ReadyToRestart { info, .. }
            | UpdateState::Error { info, .. } => info.clone(),
            UpdateState::Idle | UpdateState::Checking => return,
        };

        let mut start_install = false;
        let mut dismiss = false;
        let mut restart_outcome: Option<InstallOutcome> = None;

        let title = format!("Update Available — {}", info.tag_name);
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .min_width(520.0)
            .max_width(520.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("v{}", CURRENT_VERSION))
                            .monospace()
                            .color(Color32::from_rgb(160, 170, 185)),
                    );
                    ui.label(RichText::new("->").color(Color32::from_rgb(120, 130, 145)));
                    ui.label(
                        RichText::new(&info.tag_name)
                            .monospace()
                            .strong()
                            .color(Color32::from_rgb(100, 230, 140)),
                    );
                    if !info.published_at.is_empty() {
                        ui.label(
                            RichText::new(format!("({})", info.published_at))
                                .color(Color32::from_rgb(140, 150, 168)),
                        );
                    }
                });

                if !info.name.is_empty() && info.name != info.tag_name {
                    ui.label(RichText::new(&info.name).strong());
                }

                if let Some(asset) = &info.asset_name {
                    let size_txt = info
                        .asset_size
                        .map(|s| format!(" ({})", format_bytes(s)))
                        .unwrap_or_default();
                    ui.label(
                        RichText::new(format!("Package: {}{}", asset, size_txt))
                            .size(11.5)
                            .color(Color32::from_rgb(145, 155, 172)),
                    );
                }

                ui.add_space(8.0);
                ui.label(RichText::new("Changes").strong());
                ui.add_space(4.0);

                egui::Frame::NONE
                    .fill(Color32::from_rgb(15, 18, 24))
                    .stroke(egui::Stroke::new(1.0, Color32::from_rgb(42, 48, 62)))
                    .corner_radius(4.0)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("update_changelog_scroll")
                            .max_height(220.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    RichText::new(&info.body)
                                        .monospace()
                                        .size(12.0)
                                        .color(Color32::from_rgb(210, 218, 230)),
                                );
                            });
                    });

                ui.add_space(10.0);

                match &self.update_state {
                    UpdateState::Available(info) => {
                        ui.separator();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if !info.html_url.is_empty() {
                                ui.hyperlink_to("Release Page", &info.html_url);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let can_download = info.download_url.is_some();
                                    let update_btn = egui::Button::new(
                                        RichText::new("Update Now")
                                            .color(Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(Color32::from_rgb(35, 118, 210));
                                    if ui
                                        .add_enabled(can_download, update_btn)
                                        .on_disabled_hover_text(
                                            "No release binary found for this OS/architecture.",
                                        )
                                        .clicked()
                                    {
                                        start_install = true;
                                    }
                                    if ui.button("Later").clicked() {
                                        dismiss = true;
                                    }
                                },
                            );
                        });
                    }
                    UpdateState::Downloading {
                        downloaded, total, ..
                    } => {
                        if let Some(total) = *total {
                            let frac = (*downloaded as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                            let label = format!(
                                "Downloading... {} / {} ({:.0}%)",
                                format_bytes(*downloaded),
                                format_bytes(total),
                                frac * 100.0
                            );
                            ui.add(egui::ProgressBar::new(frac).text(label).animate(true));
                        } else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(format!(
                                    "Downloading... {}",
                                    format_bytes(*downloaded)
                                ));
                            });
                        }
                    }
                    UpdateState::Installing(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Extracting and installing update...");
                        });
                    }
                    UpdateState::ReadyToRestart { outcome, .. } => {
                        ui.label(
                            RichText::new("Update installed successfully! Restart to apply.")
                                .color(Color32::from_rgb(100, 230, 140))
                                .strong(),
                        );
                        ui.add_space(6.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = egui::Button::new(
                                RichText::new("Restart Now").color(Color32::WHITE).strong(),
                            )
                            .fill(Color32::from_rgb(35, 140, 82));
                            if ui.add(btn).clicked() {
                                restart_outcome = Some(outcome.clone());
                            }
                            if ui.button("Later").clicked() {
                                dismiss = true;
                            }
                        });
                    }
                    UpdateState::Error { message, .. } => {
                        ui.label(
                            RichText::new(format!("Update failed: {}", message))
                                .color(Color32::from_rgb(255, 110, 110)),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if !info.html_url.is_empty() {
                                ui.hyperlink_to("Download Manually", &info.html_url);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if info.download_url.is_some()
                                        && ui.button("Retry").clicked()
                                    {
                                        start_install = true;
                                    }
                                    if ui.button("Close").clicked() {
                                        dismiss = true;
                                    }
                                },
                            );
                        });
                    }
                    UpdateState::Idle | UpdateState::Checking => {}
                }
            });

        if start_install {
            self.start_update_install(info);
        } else if let Some(outcome) = restart_outcome {
            if let Err(e) = updater::relaunch_and_exit(&outcome) {
                self.log(format!("Relaunch failed: {}", e));
                self.update_state = UpdateState::Error { info, message: e };
            }
        } else if dismiss {
            self.show_update_dialog = false;
        }
    }
}
