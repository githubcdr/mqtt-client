//! Hierarchical collapsible Topic Tree (MQTT Explorer style), message history,
//! rolling throughput metrics (msgs/min, msgs/sec, bytes/sec), root-topic share stats, and diff engine.

use crate::payload::{extract_numeric_value, make_compact_preview};
use crate::protocol::{Mqtt5Properties, QoS};
use chrono::{DateTime, Local};
use similar::{ChangeTag, TextDiff};
use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct TopicMessage {
    pub timestamp: DateTime<Local>,
    pub payload: Vec<u8>,
    pub qos: QoS,
    pub retain: bool,
    pub properties: Mqtt5Properties,
    pub compact_preview: String,
    pub numeric_value: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub tag: DiffTag,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffTag {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone)]
pub struct RootTopicStat {
    pub name: String,
    pub messages: u64,
    pub bytes: u64,
    pub fraction: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ThroughputBucket {
    pub sec_index: u64,
    pub messages: u64,
    pub bytes: u64,
}

#[derive(Debug)]
pub struct TopicNode {
    pub segment: String,
    pub full_path: String,
    pub children: BTreeMap<String, TopicNode>,
    pub history: VecDeque<TopicMessage>,
    pub numeric_history: VecDeque<(f64, f64)>, // (relative_seconds, value)
    pub message_count: u64,
    pub total_subtree_messages: u64,
    pub total_subtree_bytes: u64,
    pub total_subtree_topics: usize,
    pub last_updated: Option<Instant>,
    pub expanded: bool,
}

impl TopicNode {
    pub fn new(segment: String, full_path: String, default_expanded: bool) -> Self {
        Self {
            segment,
            full_path,
            children: BTreeMap::new(),
            history: VecDeque::new(),
            numeric_history: VecDeque::new(),
            message_count: 0,
            total_subtree_messages: 0,
            total_subtree_bytes: 0,
            total_subtree_topics: 0,
            last_updated: None,
            expanded: default_expanded,
        }
    }

    pub fn latest_message(&self) -> Option<&TopicMessage> {
        self.history.front()
    }

    pub fn set_expanded_recursive(&mut self, expanded: bool) {
        if !self.full_path.is_empty() {
            self.expanded = expanded;
        }
        for child in self.children.values_mut() {
            child.set_expanded_recursive(expanded);
        }
    }

    pub fn matches_filter(&self, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        if contains_ignore_case(&self.full_path, query_lower) {
            return true;
        }
        if let Some(msg) = self.latest_message() {
            if contains_ignore_case(&msg.compact_preview, query_lower) {
                return true;
            }
        }
        self.children
            .values()
            .any(|child| child.matches_filter(query_lower))
    }
}

/// Tear down the child subtree iteratively. A single message on a topic with
/// tens of thousands of `/`-separated segments makes the tree that deep, and
/// the derived recursive drop would otherwise overflow the stack (e.g. on
/// `TopicTree::clear()` after reconnecting).
impl Drop for TopicNode {
    fn drop(&mut self) {
        let children = std::mem::take(&mut self.children);
        let mut queue: Vec<TopicNode> = children.into_values().collect();
        while let Some(mut node) = queue.pop() {
            let kids = std::mem::take(&mut node.children);
            queue.extend(kids.into_values());
        }
    }
}

/// Zero-allocation case-insensitive substring check for ASCII needles,
/// falling back to `to_lowercase()` only for non-ASCII queries.
fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(needle_lower)
}

pub struct TopicTree {
    pub root: TopicNode,
    pub total_messages_received: u64,
    pub total_bytes_received: u64,
    pub total_unique_topics: usize,
    pub start_instant: Instant,
    pub buckets: VecDeque<ThroughputBucket>,
    pub peak_msgs_per_min: f64,
}

impl Default for TopicTree {
    fn default() -> Self {
        Self::new()
    }
}

impl TopicTree {
    pub fn new() -> Self {
        Self {
            root: TopicNode::new("root".to_string(), String::new(), true),
            total_messages_received: 0,
            total_bytes_received: 0,
            total_unique_topics: 0,
            start_instant: Instant::now(),
            buckets: VecDeque::new(),
            peak_msgs_per_min: 0.0,
        }
    }

    pub fn clear(&mut self) {
        self.root = TopicNode::new("root".to_string(), String::new(), true);
        self.total_messages_received = 0;
        self.total_bytes_received = 0;
        self.total_unique_topics = 0;
        self.start_instant = Instant::now();
        self.buckets.clear();
        self.peak_msgs_per_min = 0.0;
    }

    pub fn current_sec_index(&self) -> u64 {
        self.start_instant.elapsed().as_secs()
    }

    fn record_throughput(&mut self, bytes: u64) {
        let sec = self.current_sec_index();
        if let Some(back) = self.buckets.back_mut() {
            if back.sec_index == sec {
                back.messages += 1;
                back.bytes += bytes;
            } else {
                self.buckets.push_back(ThroughputBucket {
                    sec_index: sec,
                    messages: 1,
                    bytes,
                });
            }
        } else {
            self.buckets.push_back(ThroughputBucket {
                sec_index: sec,
                messages: 1,
                bytes,
            });
        }

        let cutoff = sec.saturating_sub(120);
        while let Some(front) = self.buckets.front() {
            if front.sec_index < cutoff {
                self.buckets.pop_front();
            } else {
                break;
            }
        }

        let mpm = self.messages_per_minute();
        if mpm > self.peak_msgs_per_min {
            self.peak_msgs_per_min = mpm;
        }
    }

    /// Total messages received in the last 60 seconds (messages / minute).
    pub fn messages_last_60s(&self) -> u64 {
        let now_sec = self.current_sec_index();
        let min_sec = now_sec.saturating_sub(59);
        self.buckets
            .iter()
            .filter(|b| b.sec_index >= min_sec && b.sec_index <= now_sec)
            .map(|b| b.messages)
            .sum()
    }

    /// Instantaneous / rolling Messages per Minute rate.
    pub fn messages_per_minute(&self) -> f64 {
        let last_60 = self.messages_last_60s() as f64;
        let elapsed = self.start_instant.elapsed().as_secs_f64().clamp(1.0, 60.0);
        if elapsed < 15.0 {
            // Blend actual 60s count with short-window rate so immediate bursts show clearly
            last_60.max((self.messages_last_10s() as f64) * 6.0)
        } else {
            last_60
        }
    }

    /// Messages received in the last 10 seconds.
    pub fn messages_last_10s(&self) -> u64 {
        let now_sec = self.current_sec_index();
        let min_sec = now_sec.saturating_sub(9);
        self.buckets
            .iter()
            .filter(|b| b.sec_index >= min_sec && b.sec_index <= now_sec)
            .map(|b| b.messages)
            .sum()
    }

    /// Smooth messages per second (averaged over the last 5 seconds).
    pub fn messages_per_second(&self) -> f64 {
        let now_sec = self.current_sec_index();
        let min_sec = now_sec.saturating_sub(4);
        let sum: u64 = self
            .buckets
            .iter()
            .filter(|b| b.sec_index >= min_sec && b.sec_index <= now_sec)
            .map(|b| b.messages)
            .sum();
        let window = (now_sec - min_sec + 1).clamp(1, 5) as f64;
        sum as f64 / window
    }

    /// Bytes received in the last 60 seconds.
    pub fn bytes_last_60s(&self) -> u64 {
        let now_sec = self.current_sec_index();
        let min_sec = now_sec.saturating_sub(59);
        self.buckets
            .iter()
            .filter(|b| b.sec_index >= min_sec && b.sec_index <= now_sec)
            .map(|b| b.bytes)
            .sum()
    }

    /// Returns 30 buckets (each covering 2 seconds of the last 60 seconds) of `(messages, bytes)`
    /// for rendering a clean 60-second throughput timeline.
    pub fn series_last_60s(&self, num_bars: usize) -> Vec<(u64, u64)> {
        let num_bars = num_bars.max(6);
        let now_sec = self.current_sec_index();
        let mut out = vec![(0u64, 0u64); num_bars];

        for b in &self.buckets {
            if b.sec_index <= now_sec && now_sec - b.sec_index < 60 {
                let age = (now_sec - b.sec_index) as usize; // 0..60
                let bar_from_right = (age * num_bars) / 60;
                let idx = num_bars.saturating_sub(1 + bar_from_right);
                out[idx].0 += b.messages;
                out[idx].1 += b.bytes;
            }
        }
        out
    }

    /// Breakdown of messages and bytes per root topic, sorted descending by message count.
    pub fn root_topic_stats(&self) -> Vec<RootTopicStat> {
        let total = self.total_messages_received.max(1) as f32;
        let mut stats: Vec<RootTopicStat> = self
            .root
            .children
            .values()
            .filter(|node| node.total_subtree_messages > 0)
            .map(|node| RootTopicStat {
                name: node.segment.clone(),
                messages: node.total_subtree_messages,
                bytes: node.total_subtree_bytes,
                fraction: (node.total_subtree_messages as f32) / total,
            })
            .collect();

        stats.sort_by_key(|b| std::cmp::Reverse(b.messages));
        stats
    }

    pub fn insert_message(
        &mut self,
        topic: String,
        payload: Vec<u8>,
        qos: QoS,
        retain: bool,
        properties: Mqtt5Properties,
        max_history: usize,
    ) {
        let now_instant = Instant::now();
        let rel_secs = now_instant.duration_since(self.start_instant).as_secs_f64();
        let compact_preview = make_compact_preview(&payload);
        let numeric_value = extract_numeric_value(&payload);
        let payload_len = payload.len() as u64;

        self.total_messages_received += 1;
        self.total_bytes_received += payload_len;
        self.record_throughput(payload_len);

        let msg = TopicMessage {
            timestamp: Local::now(),
            payload,
            qos,
            retain,
            properties,
            compact_preview,
            numeric_value,
        };

        let segments: Vec<&str> = if topic.is_empty() {
            vec!["(empty)"]
        } else {
            topic.split('/').collect()
        };

        let is_new_topic = Self::insert_into_node(
            &mut self.root,
            &segments,
            msg,
            payload_len,
            rel_secs,
            now_instant,
            max_history.max(2),
        );

        if is_new_topic {
            self.total_unique_topics += 1;
        }
    }

    /// Insert one message along `segments`, creating intermediate nodes as
    /// needed. Iterative rather than recursive so that a broker sending a
    /// topic with tens of thousands of `/`-separated segments cannot
    /// overflow the stack. Returns `true` when the leaf topic is new.
    fn insert_into_node(
        root: &mut TopicNode,
        segments: &[&str],
        msg: TopicMessage,
        payload_len: u64,
        rel_secs: f64,
        now_instant: Instant,
        max_history: usize,
    ) -> bool {
        // Pass 1: walk down the path, creating missing nodes.
        let mut leaf_is_new = false;
        let mut node: &mut TopicNode = root;
        let mut current_path = String::new();
        for (depth, seg) in segments.iter().enumerate() {
            let next_path = if current_path.is_empty() && depth == 0 {
                (*seg).to_string()
            } else {
                format!("{}/{}", current_path, seg)
            };
            let default_expanded = depth < 2;
            let was_absent = !node.children.contains_key(*seg);
            let child = node
                .children
                .entry((*seg).to_string())
                .or_insert_with(|| {
                    TopicNode::new((*seg).to_string(), next_path.clone(), default_expanded)
                });
            if was_absent && depth + 1 == segments.len() {
                leaf_is_new = true;
            }
            current_path = next_path;
            node = child;
        }

        // Pass 2: walk the path again, updating subtree counters on every
        // node (including the leaf) and recording the message on the leaf.
        // When the leaf topic is new, each node above it gains one subtree
        // topic — matching the previous recursive implementation exactly.
        let mut node = root;
        for seg in segments {
            node.total_subtree_messages += 1;
            node.total_subtree_bytes += payload_len;
            node.last_updated = Some(now_instant);
            if leaf_is_new {
                node.total_subtree_topics += 1;
            }
            node = node
                .children
                .get_mut(*seg)
                .expect("topic path created in pass 1");
        }

        // Leaf node.
        node.total_subtree_messages += 1;
        node.total_subtree_bytes += payload_len;
        node.last_updated = Some(now_instant);
        node.message_count += 1;
        if let Some(val) = msg.numeric_value {
            node.numeric_history.push_back((rel_secs, val));
            while node.numeric_history.len() > 120 {
                node.numeric_history.pop_front();
            }
        }
        node.history.push_front(msg);
        while node.history.len() > max_history {
            node.history.pop_back();
        }

        leaf_is_new
    }

    pub fn find_node(&self, full_path: &str) -> Option<&TopicNode> {
        if full_path.is_empty() {
            return None;
        }
        let segments: Vec<&str> = full_path.split('/').collect();
        let mut cur = &self.root;
        for seg in segments {
            cur = cur.children.get(seg)?;
        }
        Some(cur)
    }

    /// Collect all topic paths under `full_path` (inclusive) whose latest message is retained.
    pub fn collect_retained_topics(&self, full_path: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(node) = self.find_node(full_path) {
            Self::collect_retained_recursive(node, &mut out);
        }
        out
    }

    fn collect_retained_recursive(node: &TopicNode, out: &mut Vec<String>) {
        if node.latest_message().is_some_and(|m| m.retain) && !node.full_path.is_empty() {
            out.push(node.full_path.clone());
        }
        for child in node.children.values() {
            Self::collect_retained_recursive(child, out);
        }
    }

    /// Remove a topic (and any nested sub-topics) from the tree, updating all
    /// ancestor/tree counters and pruning empty ancestor folders.
    /// Returns `(removed_topics, removed_messages)` if the node existed.
    pub fn remove_topic(&mut self, full_path: &str) -> Option<(usize, u64)> {
        if full_path.is_empty() {
            return None;
        }
        let segments: Vec<&str> = full_path.split('/').collect();
        let (removed_topics, removed_msgs, removed_bytes) =
            Self::remove_from_node(&mut self.root, &segments, 0)?;

        self.total_unique_topics = self.total_unique_topics.saturating_sub(removed_topics);
        self.total_messages_received = self.total_messages_received.saturating_sub(removed_msgs);
        self.total_bytes_received = self.total_bytes_received.saturating_sub(removed_bytes);

        Some((removed_topics, removed_msgs))
    }

    fn remove_from_node(
        node: &mut TopicNode,
        segments: &[&str],
        depth: usize,
    ) -> Option<(usize, u64, u64)> {
        let seg = segments.get(depth)?;
        let (removed_topics, removed_msgs, removed_bytes) = if depth + 1 == segments.len() {
            let removed = node.children.remove(*seg)?;
            let own_topic = usize::from(removed.message_count > 0);
            (
                removed.total_subtree_topics + own_topic,
                removed.total_subtree_messages,
                removed.total_subtree_bytes,
            )
        } else {
            let child = node.children.get_mut(*seg)?;
            let stats = Self::remove_from_node(child, segments, depth + 1)?;
            if child.children.is_empty() && child.message_count == 0 {
                node.children.remove(*seg);
            }
            stats
        };

        node.total_subtree_topics = node.total_subtree_topics.saturating_sub(removed_topics);
        node.total_subtree_messages = node.total_subtree_messages.saturating_sub(removed_msgs);
        node.total_subtree_bytes = node.total_subtree_bytes.saturating_sub(removed_bytes);

        Some((removed_topics, removed_msgs, removed_bytes))
    }
}

/// Compute a line-by-line diff between two formatted payload strings.
pub fn compute_payload_diff(old_text: &str, new_text: &str) -> Vec<DiffLine> {
    let diff = TextDiff::from_lines(old_text, new_text);
    let mut lines = Vec::new();
    for change in diff.iter_all_changes() {
        let tag = match change.tag() {
            ChangeTag::Equal => DiffTag::Equal,
            ChangeTag::Delete => DiffTag::Delete,
            ChangeTag::Insert => DiffTag::Insert,
        };
        lines.push(DiffLine {
            tag,
            text: change
                .value()
                .trim_end_matches(&['\r', '\n'][..])
                .to_string(),
        });
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_remove_leaf_prunes_empty_ancestors() {
        let mut tree = TopicTree::new();
        tree.insert_message(
            "home/living/temp".into(),
            b"21.5".to_vec(),
            QoS::AtMostOnce,
            false,
            Mqtt5Properties::default(),
            10,
        );
        tree.insert_message(
            "home/kitchen/temp".into(),
            b"22.0".to_vec(),
            QoS::AtMostOnce,
            true,
            Mqtt5Properties::default(),
            10,
        );

        assert_eq!(tree.total_unique_topics, 2);
        assert_eq!(tree.total_messages_received, 2);
        assert_eq!(
            tree.collect_retained_topics("home"),
            vec!["home/kitchen/temp".to_string()]
        );

        let removed = tree.remove_topic("home/living/temp");
        assert_eq!(removed, Some((1, 1)));
        assert!(tree.find_node("home/living/temp").is_none());
        assert!(tree.find_node("home/living").is_none());
        assert!(tree.find_node("home/kitchen/temp").is_some());
        assert_eq!(tree.total_unique_topics, 1);
        assert_eq!(tree.total_messages_received, 1);
    }

    #[test]
    fn test_deep_topic_path_inserts_without_stack_overflow() {
        // A pathological broker topic with tens of thousands of segments must
        // not overflow the stack (the insert path is iterative) and repeated
        // messages on the same deep topic count as one unique topic.
        let mut tree = TopicTree::new();
        let deep_topic: String = (0..50_000)
            .map(|i| format!("s{}", i))
            .collect::<Vec<_>>()
            .join("/");
        for _ in 0..2 {
            tree.insert_message(
                deep_topic.clone(),
                b"7".to_vec(),
                QoS::AtMostOnce,
                false,
                Mqtt5Properties::default(),
                10,
            );
        }
        assert_eq!(tree.total_unique_topics, 1);
        assert_eq!(tree.total_messages_received, 2);
        let node = tree.find_node(&deep_topic).expect("deep node exists");
        assert_eq!(node.message_count, 2);
        // Root subtree counters must track the full path (topic counted once).
        assert_eq!(tree.root.total_subtree_messages, 2);
        assert_eq!(tree.root.total_subtree_topics, 1);
    }

    #[test]
    fn test_remove_subtree_and_keep_parent_with_messages() {
        let mut tree = TopicTree::new();
        tree.insert_message(
            "sensors".into(),
            b"root-msg".to_vec(),
            QoS::AtMostOnce,
            false,
            Mqtt5Properties::default(),
            10,
        );
        tree.insert_message(
            "sensors/a/temp".into(),
            b"10".to_vec(),
            QoS::AtMostOnce,
            false,
            Mqtt5Properties::default(),
            10,
        );
        tree.insert_message(
            "sensors/a/hum".into(),
            b"50".to_vec(),
            QoS::AtMostOnce,
            false,
            Mqtt5Properties::default(),
            10,
        );

        assert_eq!(tree.total_unique_topics, 3);
        let removed = tree.remove_topic("sensors/a");
        assert_eq!(removed, Some((2, 2)));
        assert!(tree.find_node("sensors/a").is_none());
        // `sensors` has its own message so it must remain.
        assert!(tree.find_node("sensors").is_some());
        assert_eq!(tree.total_unique_topics, 1);
        assert_eq!(tree.total_messages_received, 1);
    }
}
