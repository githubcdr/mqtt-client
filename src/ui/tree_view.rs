//! Central topic tree explorer panel and recursive node rendering.

use crate::client::ClientCommand;
use crate::protocol::{Mqtt5Properties, QoS};
use crate::tree::TopicNode;
use crate::ui::{draw_status_dot, UiPalette};
use crate::{ConnectionState, MqttApp};
use eframe::egui::{self, Pos2, RichText, ScrollArea, Shape, Stroke, Ui};
use std::time::Instant;

enum TreeAction {
    ClearLocal(String),
    ClearRetainedOnBroker(String),
}

impl MqttApp {
    pub(crate) fn clear_topic_local(&mut self, topic_path: &str) {
        if let Some((topics, msgs)) = self.tree.remove_topic(topic_path) {
            let prefix = format!("{}/", topic_path);
            let clear_sel = self
                .selected_topic
                .as_deref()
                .is_some_and(|sel| sel == topic_path || sel.starts_with(&prefix));
            if clear_sel {
                self.selected_topic = None;
                self.inspector_cache = None;
            }
            self.log(format!(
                "Cleared topic '{}' ({} topic(s), {} msg(s))",
                topic_path, topics, msgs
            ));
        }
    }

    pub(crate) fn clear_retained_topic_on_broker(&mut self, topic_path: &str) {
        let retained = self.tree.collect_retained_topics(topic_path);
        let count = retained.len();
        if let Some(tx) = &self.cmd_tx {
            for topic in retained {
                let _ = tx.send(ClientCommand::Publish {
                    topic,
                    payload: Vec::new(),
                    qos: QoS::AtLeastOnce,
                    retain: true,
                    properties: Mqtt5Properties::default(),
                });
            }
        }
        self.clear_topic_local(topic_path);
        if count > 0 {
            self.log(format!(
                "Sent empty retained publish to clear {} retained topic(s) under '{}'",
                count, topic_path
            ));
        }
    }

    pub(crate) fn render_topic_tree_panel(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Topic Explorer").size(15.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button("Clear All")
                    .on_hover_text("Clear all topics from the explorer")
                    .clicked()
                {
                    self.tree.clear();
                    self.selected_topic = None;
                    self.inspector_cache = None;
                }
                let selected_for_clear = self.selected_topic.clone();
                if ui
                    .add_enabled(
                        selected_for_clear.is_some(),
                        egui::Button::new("Clear Topic"),
                    )
                    .on_hover_text("Remove the selected topic (and any sub-topics) from the explorer")
                    .clicked()
                {
                    if let Some(topic) = selected_for_clear {
                        self.clear_topic_local(&topic);
                    }
                }
                let pause_txt = if self.paused { "Resume" } else { "Pause" };
                if ui.button(pause_txt).clicked() {
                    self.paused = !self.paused;
                }
                if ui.button("- Collapse All").clicked() {
                    self.tree.root.set_expanded_recursive(false);
                }
                if ui.button("+ Expand All").clicked() {
                    self.tree.root.set_expanded_recursive(true);
                }
            });
        });

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label("Filter:");
            let clear_w = if self.search_filter.is_empty() {
                0.0
            } else {
                26.0
            };
            let filter_w = (ui.available_width() - clear_w).max(120.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.search_filter)
                    .hint_text("Filter topics or payload values...")
                    .desired_width(filter_w),
            );
            if !self.search_filter.is_empty() && ui.small_button("x").clicked() {
                self.search_filter.clear();
            }
        });

        ui.separator();

        if self.tree.root.children.is_empty() {
            let pal = UiPalette::from_ui(ui);
            ui.vertical_centered(|ui| {
                ui.add_space(60.0);
                ui.label(
                    RichText::new("No MQTT messages in topic tree yet.")
                        .size(16.0)
                        .color(pal.text_muted),
                );
                ui.add_space(8.0);
                ui.label(
                    "Connect to a broker or click '+ Sample Data' in the top-right to explore.",
                );
                ui.add_space(12.0);
                if ui.button("+ Generate Sample MQTT Traffic Now").clicked() {
                    self.inject_sample_traffic();
                }
            });
            return;
        }

        let query_lower = self.search_filter.trim().to_lowercase();
        let now = Instant::now();
        let mut clicked_topic: Option<String> = None;
        let mut pending_action: Option<TreeAction> = None;
        let selected_clone = self.selected_topic.clone();
        let is_connected = self.conn_state == ConnectionState::Connected;

        ScrollArea::both()
            .id_salt("topic_tree_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for child in self.tree.root.children.values_mut() {
                    Self::render_tree_node(
                        ui,
                        child,
                        0,
                        &query_lower,
                        now,
                        selected_clone.as_deref(),
                        is_connected,
                        &mut clicked_topic,
                        &mut pending_action,
                    );
                }
            });

        if let Some(topic) = clicked_topic {
            self.selected_topic = Some(topic);
            self.selected_history_idx = 0;
            self.compare_history_idx = 1;
        }

        if let Some(action) = pending_action {
            match action {
                TreeAction::ClearLocal(topic) => self.clear_topic_local(&topic),
                TreeAction::ClearRetainedOnBroker(topic) => {
                    self.clear_retained_topic_on_broker(&topic)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tree_node(
        ui: &mut Ui,
        node: &mut TopicNode,
        depth: usize,
        query_lower: &str,
        now: Instant,
        selected_topic: Option<&str>,
        is_connected: bool,
        clicked_topic: &mut Option<String>,
        pending_action: &mut Option<TreeAction>,
    ) {
        if !query_lower.is_empty() && !node.matches_filter(query_lower) {
            return;
        }

        let has_children = !node.children.is_empty();
        let is_selected = selected_topic == Some(node.full_path.as_str());
        let recently_updated = node
            .last_updated
            .map(|t| now.duration_since(t).as_millis() < 1800)
            .unwrap_or(false);

        ui.horizontal(|ui| {
            let pal = UiPalette::from_ui(ui);
            ui.add_space((depth as f32) * 16.0);

            if has_children {
                if draw_chevron_button(ui, node.expanded) {
                    node.expanded = !node.expanded;
                }
            } else {
                ui.add_space(18.0);
            }

            if recently_updated {
                draw_status_dot(ui, 3.5, pal.accent_green);
            }

            let seg_color = if is_selected {
                pal.selected_text
            } else if has_children {
                pal.accent_blue
            } else {
                pal.text_primary
            };

            let resp = ui.selectable_label(
                is_selected,
                RichText::new(&node.segment).color(seg_color).strong(),
            );
            if resp.clicked() {
                if node.message_count > 0 {
                    *clicked_topic = Some(node.full_path.clone());
                } else if has_children {
                    node.expanded = !node.expanded;
                    *clicked_topic = Some(node.full_path.clone());
                }
            }
            let has_retained = node_has_retained(node);
            resp.context_menu(|ui| {
                let clear_label = if has_children {
                    "Clear Subtree"
                } else {
                    "Clear Topic"
                };
                if ui.button(clear_label).clicked() {
                    *pending_action = Some(TreeAction::ClearLocal(node.full_path.clone()));
                    ui.close();
                }
                if is_connected && has_retained {
                    if ui
                        .button("Clear Retained on Broker")
                        .on_hover_text(
                            "Publish an empty retained message to remove retained state on the broker",
                        )
                        .clicked()
                    {
                        *pending_action =
                            Some(TreeAction::ClearRetainedOnBroker(node.full_path.clone()));
                        ui.close();
                    }
                }
                ui.separator();
                if ui.button("Copy Topic").clicked() {
                    ui.ctx().copy_text(node.full_path.clone());
                    ui.close();
                }
            });

            if has_children {
                ui.label(
                    RichText::new(format!(
                        "({} topics, {} msgs)",
                        node.children.len(),
                        node.total_subtree_messages
                    ))
                    .size(11.0)
                    .color(pal.text_muted),
                );
            }

            if let Some(latest) = node.latest_message() {
                if latest.retain {
                    ui.label(
                        RichText::new("RETAIN")
                            .size(10.0)
                            .color(pal.accent_amber)
                            .strong(),
                    );
                }
                ui.label(
                    RichText::new(format!("= {}", latest.compact_preview))
                        .monospace()
                        .size(12.0)
                        .color(pal.accent_green),
                );
            }
        });

        if has_children && (node.expanded || !query_lower.is_empty()) {
            for child in node.children.values_mut() {
                Self::render_tree_node(
                    ui,
                    child,
                    depth + 1,
                    query_lower,
                    now,
                    selected_topic,
                    is_connected,
                    clicked_topic,
                    pending_action,
                );
            }
        }
    }
}

fn node_has_retained(node: &TopicNode) -> bool {
    if node.latest_message().is_some_and(|m| m.retain) {
        return true;
    }
    node.children.values().any(node_has_retained)
}

/// Paint a crisp clickable expand/collapse triangle for topic tree nodes.
fn draw_chevron_button(ui: &mut Ui, expanded: bool) -> bool {
    let pal = UiPalette::from_ui(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, pal.hover_bg);
    }
    let c = rect.center();
    let color = if resp.hovered() {
        pal.text_primary
    } else {
        pal.text_muted
    };
    let pts = if expanded {
        vec![
            Pos2::new(c.x - 4.0, c.y - 2.0),
            Pos2::new(c.x + 4.0, c.y - 2.0),
            Pos2::new(c.x, c.y + 3.5),
        ]
    } else {
        vec![
            Pos2::new(c.x - 2.0, c.y - 4.0),
            Pos2::new(c.x + 3.5, c.y),
            Pos2::new(c.x - 2.0, c.y + 4.0),
        ]
    };
    ui.painter()
        .add(Shape::convex_polygon(pts, color, Stroke::NONE));
    resp.clicked()
}
