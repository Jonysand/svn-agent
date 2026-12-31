use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub repo_root: Option<String>,
    pub default_url: Option<String>,
    pub message_regex: Option<String>,
    pub message_placeholder: Option<String>,
    pub message_hint: Option<String>,
    pub wc_search_roots: Vec<PathBuf>,
    pub wc_config_files: Vec<PathBuf>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            repo_root: None,
            default_url: None,
            message_regex: None,
            message_placeholder: None,
            message_hint: None,
            wc_search_roots: Vec::new(),
            wc_config_files: Vec::new(),
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn config_path_for(data_dir: &Path) -> PathBuf {
    if let Ok(p) = std::env::var("SVNAGENT_CONFIG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    data_dir.join("config.json")
}

pub fn load_config(data_dir: &Path) -> AgentConfig {
    let mut cfg = AgentConfig::default();
    let path = config_path_for(data_dir);
    if let Ok(s) = std::fs::read_to_string(&path) {
        if let Ok(v) = serde_json::from_str::<Value>(&s) {
            cfg.repo_root = v.get("repo_root").and_then(|x| x.as_str()).and_then(non_empty);
            cfg.default_url = v.get("default_url").and_then(|x| x.as_str()).and_then(non_empty);
            cfg.message_regex = v.get("message_regex").and_then(|x| x.as_str()).and_then(non_empty);
            cfg.message_placeholder = v.get("message_placeholder").and_then(|x| x.as_str()).and_then(non_empty);
            cfg.message_hint = v.get("message_hint").and_then(|x| x.as_str()).and_then(non_empty);
            if let Some(arr) = v.get("wc_search_roots").and_then(|x| x.as_array()) {
                cfg.wc_search_roots = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
            if let Some(arr) = v.get("wc_config_files").and_then(|x| x.as_array()) {
                cfg.wc_config_files = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
            }
        }
    }

    if let Ok(v) = std::env::var("SVNAGENT_REPO_ROOT") {
        if let Some(n) = non_empty(&v) {
            cfg.repo_root = Some(n);
        }
    }
    if let Ok(v) = std::env::var("SVNAGENT_DEFAULT_URL") {
        if let Some(n) = non_empty(&v) {
            cfg.default_url = Some(n);
        }
    }
    if let Ok(v) = std::env::var("SVNAGENT_MESSAGE_REGEX") {
        cfg.message_regex = non_empty(&v);
    }
    if let Ok(v) = std::env::var("SVNAGENT_MESSAGE_PLACEHOLDER") {
        cfg.message_placeholder = non_empty(&v);
    }
    if let Ok(v) = std::env::var("SVNAGENT_MESSAGE_HINT") {
        cfg.message_hint = non_empty(&v);
    }
    if let Ok(v) = std::env::var("SVNAGENT_WC_ROOTS") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        let list: Vec<PathBuf> = v
            .split([sep, ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if !list.is_empty() {
            cfg.wc_search_roots = list;
        }
    }
    cfg
}

pub fn validate_commit_message(cfg: &AgentConfig, msg: &str, allow_placeholder: bool) -> Result<(), String> {
    crate::log_guard::validate_log_text(msg)?;
    let t = msg.trim();
    if t.is_empty() {
        return Err("提交说明（commit message）不能为空".into());
    }
    if allow_placeholder {
        return Ok(());
    }
    if let Some(ph) = &cfg.message_placeholder {
        if !ph.is_empty() && (t == ph || t.starts_with(&format!("{} ", ph))) {
            let hint = cfg
                .message_hint
                .clone()
                .unwrap_or_else(|| format!("请填写符合仓库规范的提交说明（当前仍为占位前缀 {}）", ph));
            return Err(format!("提交说明仍是默认占位内容 '{}', {}", ph, hint));
        }
    }
    if let Some(re_pat) = &cfg.message_regex {
        match regex::Regex::new(re_pat) {
            Ok(re) => {
                if !re.is_match(t) {
                    let hint = cfg
                        .message_hint
                        .clone()
                        .unwrap_or_else(|| format!("提交说明需匹配正则 {}", re_pat));
                    return Err(format!("提交说明不符合仓库提交钩子规范：{}", hint));
                }
            }
            Err(_) => {}
        }
    }
    Ok(())
}

pub fn message_rule_json(cfg: &AgentConfig) -> Value {
    json!({
        "message_regex": cfg.message_regex.clone().unwrap_or_default(),
        "message_placeholder": cfg.message_placeholder.clone().unwrap_or_default(),
        "message_hint": cfg.message_hint.clone().unwrap_or_default(),
        "log_encoding_guard": crate::log_guard::message_rule_json_extra(),
    })
}
