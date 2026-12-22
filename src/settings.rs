//! Small app settings that are not secrets, kept in `settings.json` next to the
//! notes database. Secrets (API keys, Google tokens) live in [`crate::secrets`].

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Id of the rephraser's AI provider, see [`crate::rephrase::PROVIDERS`].
    pub rephrase_provider: String,
    /// Model chosen per provider id; empty or missing means the provider's default.
    pub rephrase_models: std::collections::BTreeMap<String, String>,
    /// Last chosen calendar reminders, in minutes before the event; -1 means off
    /// and missing means never chosen.
    pub calendar_notify_minutes: Option<i64>,
    pub calendar_email_minutes: Option<i64>,
}

pub fn data_dir() -> PathBuf {
    gtk::glib::user_data_dir().join("devsticky")
}

fn path() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn load() -> Settings {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(settings: &Settings) {
    let result = std::fs::create_dir_all(data_dir())
        .and_then(|_| std::fs::write(path(), serde_json::to_string_pretty(settings).unwrap()));
    if let Err(e) = result {
        eprintln!("devsticky: saving settings failed: {e}");
    }
}
