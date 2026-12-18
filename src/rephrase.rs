//! Formal / academic English rephraser, powered by an AI model the user picks.
//!
//! Every supported provider speaks the OpenAI "chat completions" format and has a
//! free tier; the user pastes their own API key. Text is sent only when the user
//! clicks Convert.

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Formal,
    Academic,
}

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    pub endpoint: &'static str,
    pub default_model: &'static str,
    /// Other good free models, offered as suggestions.
    pub suggested_models: &'static [&'static str],
    /// Where to get a (free) API key.
    pub key_url: &'static str,
}

/// The first entry is the recommended default.
pub const PROVIDERS: &[Provider] = &[
    Provider {
        id: "gemini",
        name: "Google Gemini (free tier, recommended)",
        endpoint: "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
        default_model: "gemini-3.5-flash-lite",
        suggested_models: &["gemini-3.5-flash-lite"],
        key_url: "https://aistudio.google.com/app/apikey",
    },
    Provider {
        id: "groq",
        name: "Groq (free tier, very fast)",
        endpoint: "https://api.groq.com/openai/v1/chat/completions",
        default_model: "llama-3.3-70b-versatile",
        suggested_models: &["llama-3.3-70b-versatile", "openai/gpt-oss-120b"],
        key_url: "https://console.groq.com/keys",
    },
    Provider {
        id: "openrouter",
        name: "OpenRouter (free models)",
        endpoint: "https://openrouter.ai/api/v1/chat/completions",
        default_model: "meta-llama/llama-3.3-70b-instruct:free",
        suggested_models: &[
            "meta-llama/llama-3.3-70b-instruct:free",
            "deepseek/deepseek-chat-v3-0324:free",
        ],
        key_url: "https://openrouter.ai/settings/keys",
    },
];

pub fn provider(id: &str) -> &'static Provider {
    PROVIDERS.iter().find(|p| p.id == id).unwrap_or(&PROVIDERS[0])
}

/// The keychain entry holding a provider's API key.
pub fn key_name(provider_id: &str) -> String {
    format!("rephrase-api-key-{provider_id}")
}

const COMMON_RULES: &str = "\
Rules:
- Preserve the original meaning, facts, numbers, names, technical terms, and the order of ideas exactly. Do not add new claims, examples, opinions, or citations, and do not remove information.
- Correct all grammar, spelling, punctuation, and agreement errors. Use consistent British or American spelling, following the input; default to American English.
- Remove contractions, slang, filler words, and redundancy.
- Keep paragraph breaks, lists, and Markdown formatting from the input; keep code, URLs, and quoted material unchanged.
- If the input is a single sentence or a fragment, return a single polished sentence.
- Output ONLY the rewritten text: no preamble, no quotation marks around it, no notes or explanations.";

fn system_prompt(mode: Mode) -> String {
    let style = match mode {
        Mode::Formal => "\
You are an expert editor of professional English. Rewrite the user's text in a formal, \
polished register suitable for official correspondence, business reports, and professional emails.
Style:
- Clear, courteous, and direct; prefer precise vocabulary over casual phrasing (e.g. \"obtain\" rather than \"get\", \"regarding\" rather than \"about\" where natural).
- Use complete, well-structured sentences of varied length; avoid exaggeration and emotional language.
- Keep the author's point of view (first person stays first person) and the intent of requests or instructions.",
        Mode::Academic => "\
You are an expert academic editor. Rewrite the user's text in the register of a peer-reviewed \
scholarly paper or thesis.
Style:
- Objective, precise, and concise; prefer impersonal or passive constructions where they read naturally, and avoid first-person narrative unless the text describes the author's own method.
- Use discipline-appropriate, formal vocabulary and nominalisation in moderation; avoid colloquialisms, rhetorical questions, and absolute claims.
- Apply appropriate hedging to claims (e.g. \"suggests\", \"may indicate\", \"appears to\") without weakening statements of established fact.
- Improve logical flow with academic transitions (e.g. \"Furthermore\", \"In contrast\", \"Consequently\").",
    };
    format!("{style}\n{COMMON_RULES}")
}

fn agent(timeout_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .http_status_as_error(false)
        .build()
        .into()
}

/// The result of a conversion.
pub struct Reply {
    pub text: String,
    /// Set when the chosen model was retired and another one was used instead.
    pub switched_to: Option<String>,
}

/// Blocking: call it off the GTK main thread.
///
/// Providers retire models regularly. If the model is gone (404), this picks the
/// best one from the provider's current list and tries once more with it.
pub fn rephrase(provider: &Provider, model: &str, api_key: &str, mode: Mode, text: &str) -> Result<Reply> {
    if api_key.trim().is_empty() {
        bail!("Add your API key in Rephraser Settings first");
    }
    let model = if model.trim().is_empty() { provider.default_model } else { model.trim() };
    let (status, reply) = send(provider, model, api_key, mode, text)?;
    if status != 404 {
        return Ok(Reply { text: parse_reply(status, &reply)?, switched_to: None });
    }
    let replacement = list_models(provider, api_key)
        .ok()
        .and_then(|models| pick_model(provider, &models))
        .filter(|m| m != model);
    let Some(replacement) = replacement else {
        return Err(parse_reply(status, &reply).unwrap_err());
    };
    let (status, reply) = send(provider, &replacement, api_key, mode, text)?;
    Ok(Reply { text: parse_reply(status, &reply)?, switched_to: Some(replacement) })
}

fn send(provider: &Provider, model: &str, api_key: &str, mode: Mode, text: &str) -> Result<(u16, String)> {
    let body = json!({
        "model": model,
        "temperature": 0.3,
        "messages": [
            { "role": "system", "content": system_prompt(mode) },
            { "role": "user", "content": text },
        ],
    });
    let mut resp = agent(90)
        .post(provider.endpoint)
        .header("Authorization", &format!("Bearer {}", api_key.trim()))
        .header("Content-Type", "application/json")
        .header("User-Agent", concat!("DevSticky/", env!("CARGO_PKG_VERSION")))
        // OpenRouter shows this on its dashboard; others ignore it.
        .header("X-Title", "DevSticky")
        .send(body.to_string())
        .context("couldn't reach the AI service. Are you online?")?;
    let status = resp.status().as_u16();
    let reply = resp.body_mut().read_to_string().context("reading the AI service's reply")?;
    Ok((status, reply))
}

/// Blocking. The models the provider offers right now (OpenAI-style `/models`).
pub fn list_models(provider: &Provider, api_key: &str) -> Result<Vec<String>> {
    if api_key.trim().is_empty() {
        bail!("no API key");
    }
    let url = provider.endpoint.replace("/chat/completions", "/models");
    let mut resp = agent(20)
        .get(&url)
        .header("Authorization", &format!("Bearer {}", api_key.trim()))
        .header("User-Agent", concat!("DevSticky/", env!("CARGO_PKG_VERSION")))
        .call()
        .context("couldn't reach the AI service")?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string()?;
    if !(200..300).contains(&status) {
        bail!("listing models failed ({status})");
    }
    Ok(parse_models(&body))
}

fn parse_models(json: &str) -> Vec<String> {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    v["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| m["id"].as_str())
                // Gemini lists "models/gemini-…"; the chat endpoint takes the bare name.
                .map(|id| id.trim_start_matches("models/").to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a model id looks like a general text-chat model.
fn is_chat_model(id: &str) -> bool {
    const NOT_CHAT: &[&str] = &[
        "embed", "tts", "audio", "image", "vision", "live", "whisper", "guard", "moderation",
        "aqa", "imagen", "veo", "robotics", "computer-use", "native", "transcribe", "realtime",
    ];
    let id = id.to_ascii_lowercase();
    !NOT_CHAT.iter().any(|w| id.contains(w))
}

/// The version number in a model id ("gemini-3.5-flash" → [3, 5]), for ranking.
fn version_of(id: &str) -> Vec<u32> {
    let start = id.find(|c: char| c.is_ascii_digit());
    let Some(start) = start else { return Vec::new() };
    id[start..]
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap_or("")
        .split('.')
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// Ranks models that suit rephrasing, best first: the provider's preferred kind,
/// then stable before preview, then newest.
pub fn rank_models(provider: &Provider, models: &[String]) -> Vec<String> {
    let preferred = |id: &str| -> bool {
        match provider.id {
            "gemini" => id.contains("flash") && id.starts_with("gemini"),
            "openrouter" => id.ends_with(":free"),
            _ => true,
        }
    };
    let mut list: Vec<&String> = models
        .iter()
        .filter(|m| is_chat_model(m))
        .filter(|m| provider.id != "gemini" || m.starts_with("gemini"))
        .filter(|m| provider.id != "openrouter" || m.ends_with(":free"))
        .collect();
    list.sort_by(|a, b| {
        let key = |m: &str| {
            let unstable = m.contains("preview") || m.contains("exp") || m.contains("latest");
            (!preferred(m), unstable, std::cmp::Reverse(version_of(m)), m.len())
        };
        key(a).cmp(&key(b)).then_with(|| a.cmp(b))
    });
    list.into_iter().cloned().collect()
}

pub fn pick_model(provider: &Provider, models: &[String]) -> Option<String> {
    rank_models(provider, models).into_iter().next()
}

fn parse_reply(status: u16, reply: &str) -> Result<String> {
    let v: Value = serde_json::from_str(reply).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        // OpenAI style: {"error":{"message":…}}; Gemini sometimes wraps it in a list.
        let msg = v["error"]["message"]
            .as_str()
            .or_else(|| v[0]["error"]["message"].as_str())
            .unwrap_or("");
        return Err(match status {
            401 | 403 => anyhow!("the API key was rejected ({status}). Check it in Rephraser Settings"),
            404 => anyhow!("model not found ({status}). Pick another model in Rephraser Settings"),
            429 => anyhow!("free-tier limit reached; wait a minute and try again"),
            _ if !msg.is_empty() => anyhow!("{msg} ({status})"),
            _ => anyhow!("the AI service returned an error ({status})"),
        });
    }
    let text = v["choices"][0]["message"]["content"]
        .as_str()
        .context("unexpected reply from the AI service")?
        .trim();
    if text.is_empty() {
        bail!("the model returned no text; try again or pick another model");
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_success() {
        let r = r#"{"choices":[{"message":{"role":"assistant","content":"  Hello.\n"}}]}"#;
        assert_eq!(parse_reply(200, r).unwrap(), "Hello.");
    }

    #[test]
    fn explains_errors() {
        assert!(parse_reply(401, "{}").unwrap_err().to_string().contains("API key"));
        assert!(parse_reply(429, "{}").unwrap_err().to_string().contains("limit"));
        let e = r#"[{"error":{"message":"bad thing"}}]"#;
        assert!(parse_reply(400, e).unwrap_err().to_string().contains("bad thing"));
        assert!(parse_reply(200, r#"{"choices":[]}"#).is_err());
    }

    #[test]
    fn picks_a_good_replacement_model() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let gemini = provider("gemini");
        let models = parse_models(
            r#"{"data":[{"id":"models/gemini-2.0-flash"},{"id":"models/text-embedding-004"},
            {"id":"models/gemini-3.5-flash-lite"},{"id":"models/gemini-4-flash-preview"},
            {"id":"models/gemini-3.5-pro"},{"id":"models/gemini-3.5-flash-tts"}]}"#,
        );
        assert_eq!(models[0], "gemini-2.0-flash");
        assert_eq!(pick_model(gemini, &models).as_deref(), Some("gemini-3.5-flash-lite"));
        let or = provider("openrouter");
        let m = ids(&["openai/gpt-5", "meta-llama/llama-4:free", "meta-llama/llama-3.3-70b-instruct:free"]);
        assert_eq!(pick_model(or, &m).as_deref(), Some("meta-llama/llama-4:free"));
        assert_eq!(version_of("gemini-3.5-flash"), vec![3, 5]);
    }

    #[test]
    fn unknown_provider_falls_back_to_default() {
        assert_eq!(provider("nope").id, "gemini");
    }
}
