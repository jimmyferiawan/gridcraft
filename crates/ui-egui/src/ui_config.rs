//! Unified UI, shortcut, single-file lock, author, and batch-limit configuration.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_BATCH_FILES: usize = 20;
pub const DEFAULT_MAX_FILE_BYTES: u64 = 100 << 20;
pub const DEFAULT_MAX_BATCH_TOTAL_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct UiConfig {
    pub lock_single_file: bool,
    pub review_mode: bool,
    pub hide_titlebar: bool,
    pub hide_file_tab: bool,
    pub hide_ribbon: bool,
    pub hidden_tabs: HashSet<String>,
    pub hidden_actions: HashSet<String>,
    pub blocked_shortcuts: HashSet<String>,
    pub author_name: Option<String>,
    pub author_initials: Option<String>,
    pub max_batch_files: usize,
    pub max_file_bytes: u64,
    pub max_batch_total_bytes: u64,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            lock_single_file: false,
            review_mode: false,
            hide_titlebar: false,
            hide_file_tab: false,
            hide_ribbon: false,
            hidden_tabs: HashSet::new(),
            hidden_actions: HashSet::new(),
            blocked_shortcuts: HashSet::new(),
            author_name: None,
            author_initials: None,
            max_batch_files: DEFAULT_MAX_BATCH_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_batch_total_bytes: DEFAULT_MAX_BATCH_TOTAL_BYTES,
        }
    }
}

impl UiConfig {
    /// Parse configuration from a URL query string (with or without leading `?`).
    pub fn from_query_str(query: &str) -> Self {
        let mut cfg = Self::default();
        let query = query.strip_prefix('?').unwrap_or(query);
        let mut lock_override: Option<bool> = None;
        let mut is_host_parent = false;

        for pair in query.split('&').filter(|s| !s.is_empty()) {
            let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = percent_decode(raw_k).to_ascii_lowercase();
            let val = percent_decode(raw_v);
            match key.as_str() {
                "host" if val.eq_ignore_ascii_case("parent") => is_host_parent = true,
                "lock_single_file" => lock_override = parse_bool(&val),
                "mode" if val.eq_ignore_ascii_case("review") => cfg.review_mode = true,
                "review_mode" => cfg.review_mode = parse_bool(&val).unwrap_or(true),
                "hide_titlebar" => cfg.hide_titlebar = parse_bool(&val).unwrap_or(true),
                "hide_file_tab" => cfg.hide_file_tab = parse_bool(&val).unwrap_or(true),
                "hide_ribbon" => cfg.hide_ribbon = parse_bool(&val).unwrap_or(true),
                "hide_tabs" | "hidden_tabs" => {
                    for tab in val.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
                        if tab == "file" {
                            cfg.hide_file_tab = true;
                        }
                        cfg.hidden_tabs.insert(tab);
                    }
                }
                "hidden_actions" => {
                    for act in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        cfg.hidden_actions.insert(act.to_string());
                    }
                }
                "blocked_shortcuts" => {
                    for sc in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        cfg.blocked_shortcuts.insert(normalize_shortcut(sc));
                    }
                }
                "author" => {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        cfg.author_name = Some(trimmed.to_string());
                    }
                }
                "initials" => {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() {
                        cfg.author_initials = Some(trimmed.to_string());
                    }
                }
                "max_batch_files" => {
                    if let Ok(n) = val.trim().parse::<usize>() && n > 0 {
                        cfg.max_batch_files = n;
                    }
                }
                "max_file_mb" => {
                    if let Ok(mb) = val.trim().parse::<u64>() && mb > 0 {
                        cfg.max_file_bytes = mb.saturating_mul(1 << 20);
                    }
                }
                "max_file_bytes" => {
                    if let Ok(b) = val.trim().parse::<u64>() && b > 0 {
                        cfg.max_file_bytes = b;
                    }
                }
                "max_batch_total_mb" => {
                    if let Ok(mb) = val.trim().parse::<u64>() && mb > 0 {
                        cfg.max_batch_total_bytes = mb.saturating_mul(1 << 20);
                    }
                }
                "max_batch_total_bytes" => {
                    if let Ok(b) = val.trim().parse::<u64>() && b > 0 {
                        cfg.max_batch_total_bytes = b;
                    }
                }
                _ => {}
            }
        }

        cfg.lock_single_file = lock_override.unwrap_or(is_host_parent);
        cfg
    }

    pub fn is_tab_visible(&self, tab: &str) -> bool {
        if self.hide_ribbon || self.review_mode {
            return false;
        }
        if tab.eq_ignore_ascii_case("file") && (self.hide_file_tab || self.lock_single_file) {
            return false;
        }
        !self.hidden_tabs.contains(&tab.to_ascii_lowercase())
    }

    pub fn is_action_enabled(&self, action_id: &str) -> bool {
        if self.lock_single_file && is_locked_single_file_action(action_id) {
            return false;
        }
        if self.review_mode && !is_review_mode_allowed_action(action_id) {
            return false;
        }
        !self.hidden_actions.iter().any(|h| h.eq_ignore_ascii_case(action_id))
    }

    pub fn is_shortcut_allowed(&self, combo: &str) -> bool {
        let norm = normalize_shortcut(combo);
        if norm.is_empty() {
            return true;
        }
        if self.blocked_shortcuts.iter().any(|b| normalize_shortcut(b) == norm) {
            return false;
        }
        for action_id in shortcuts_to_actions(&norm) {
            if !self.is_action_enabled(action_id) {
                return false;
            }
        }
        if (self.hide_file_tab || self.lock_single_file) && norm == "alt+f" {
            return false;
        }
        true
    }
}

fn is_locked_single_file_action(action_id: &str) -> bool {
    matches!(
        action_id,
        "file.open"
            | "file.new"
            | "file.saveAs"
            | "file.save_as"
            | "file.close"
            | "ui.openFileDialog"
            | "ui.window.close"
    )
}

fn is_review_mode_allowed_action(action_id: &str) -> bool {
    action_id.starts_with("view.")
        || action_id.starts_with("selection.")
        || action_id.starts_with("ui.")
        || matches!(
            action_id,
            "file.save"
                | "file.saveBytes"
                | "file.properties"
                | "sheet.activate"
                | "sheet.next"
                | "sheet.previous"
                | "review.newComment"
                | "review.replyComment"
                | "review.deleteComment"
                | "review.previousComment"
                | "review.nextComment"
                | "review.showComments"
                | "review.newNote"
                | "review.showNote"
                | "review.showAllNotes"
        )
}

fn shortcuts_to_actions(norm: &str) -> &'static [&'static str] {
    match norm {
        "ctrl+o" => &["file.open"],
        "ctrl+n" => &["file.new"],
        "ctrl+s" => &["file.save"],
        "ctrl+shift+s" | "f12" => &["file.saveAs"],
        "ctrl+p" => &["file.print"],
        "ctrl+w" | "ctrl+f4" => &["file.close"],
        "alt+f" => &["ui.backstage"],
        _ => &[],
    }
}

pub fn normalize_shortcut(combo: &str) -> String {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut key = String::new();

    for part in combo.split(['+', ' ']).map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" | "command" | "mod" | "super" | "⌘" => ctrl = true,
            "alt" | "option" | "opt" | "⌥" => alt = true,
            "shift" | "⇧" => shift = true,
            other => key = other.to_ascii_lowercase(),
        }
    }
    if key.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    if ctrl {
        out.push("ctrl");
    }
    if alt {
        out.push("alt");
    }
    if shift {
        out.push("shift");
    }
    out.push(&key);
    out.join("+")
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gridcraft_ui_config_defaults_and_overrides() {
        let cfg = UiConfig::from_query_str("?host=parent&hide_tabs=file,automate&hidden_actions=file.print&blocked_shortcuts=Ctrl+P&author=Ani&initials=AN");
        assert!(cfg.lock_single_file);
        assert!(cfg.hide_file_tab);
        assert!(!cfg.is_tab_visible("File"));
        assert!(!cfg.is_tab_visible("Automate"));
        assert!(cfg.is_tab_visible("Home"));
        assert!(!cfg.is_action_enabled("file.open"));
        assert!(!cfg.is_action_enabled("file.new"));
        assert!(!cfg.is_action_enabled("file.saveAs"));
        assert!(cfg.is_action_enabled("file.save"));
        assert!(!cfg.is_shortcut_allowed("Ctrl+O"));
        assert!(!cfg.is_shortcut_allowed("Cmd+N"));
        assert!(!cfg.is_shortcut_allowed("Alt+F"));
        assert!(!cfg.is_shortcut_allowed("Ctrl+P"));
        assert!(cfg.is_shortcut_allowed("Ctrl+S"));
        assert_eq!(cfg.author_name.as_deref(), Some("Ani"));
        assert_eq!(cfg.author_initials.as_deref(), Some("AN"));
    }
}
