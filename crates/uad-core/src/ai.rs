//! AI enrichment for packages: a friendly name, a one-sentence description, a
//! remove-safety verdict and a purpose [`Category`](crate::category::Category).
//!
//! UAD's curated `uad_lists.json` covers most system packages, but third-party
//! apps and unknown system packages have no human-readable name and no purpose.
//! This module asks an OpenAI-compatible endpoint — on this machine the local
//! ai-switchboard, which fails over between free providers — and caches the
//! answers on disk (keyed by package id), so each package costs at most one
//! lookup, ever. Everything degrades gracefully: if the endpoint is unreachable
//! or answers nonsense, callers simply get nothing and fall back to the raw id
//! and the offline category rules.
//!
//! Configuration (env, both optional):
//! - `UAD_AI_PROXY_URL` — base URL (default `http://127.0.0.1:6800`); the
//!   request goes to `<base>/v1/chat/completions`
//! - `UAD_AI_PROXY_KEY` — bearer token (the switchboard's `uad` caller label)

use crate::CACHE_DIR;
use log::warn;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

/// A free-provider failover walk can take over a minute before it answers.
const TIMEOUT: Duration = Duration::from_secs(90);
/// Package ids per enrichment request: one round-trip names a whole batch
/// instead of hammering rate-limited free providers once per package.
const IDS_PER_REQUEST: usize = 15;

pub const AI_CACHE_FNAME: &str = "ai_enrich.json";

/// One enriched package, as returned by the AI and stored in the cache.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiInfo {
    /// Short human app name, e.g. `Netflix`.
    #[serde(default)]
    pub friendly_name: String,
    /// One concise sentence: what the app/service does.
    #[serde(default)]
    pub description: String,
    /// One of `safe` / `caution` / `unsafe` — whether *removing* it risks
    /// breaking the Android system (not whether the user wants the app).
    #[serde(default)]
    pub safe_to_remove: String,
    /// Purpose group, one of the [`Category`](crate::category::Category)
    /// labels. Empty for entries cached before categories existed.
    #[serde(default)]
    pub category: String,
    /// The conversation held about this package, replayed when the chat panel
    /// is reopened. Asking the model to regenerate an answer it already gave
    /// costs a round-trip and returns the same text, so the thread is kept
    /// until the user explicitly clears it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat: Vec<ChatTurn>,
}

/// One turn of a stored conversation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatTurn {
    /// `true` for the user's question, `false` for the assistant's reply.
    pub from_user: bool,
    pub text: String,
}

impl AiInfo {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.friendly_name.is_empty() && self.description.is_empty()
    }
}

/// Map of `package id -> AiInfo`.
pub type AiCache = HashMap<String, AiInfo>;

fn cache_path() -> PathBuf {
    CACHE_DIR.join(AI_CACHE_FNAME)
}

/// Load the on-disk enrichment cache. Missing/corrupt file -> empty map.
#[must_use]
pub fn load_cache() -> AiCache {
    match std::fs::read_to_string(cache_path()) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
            warn!("AI cache parse failed, ignoring: {e}");
            AiCache::new()
        }),
        Err(_) => AiCache::new(),
    }
}

/// Persist the enrichment cache to disk (best-effort).
pub fn save_cache(cache: &AiCache) {
    match serde_json::to_string_pretty(cache) {
        Ok(s) => {
            if let Err(e) = std::fs::write(cache_path(), s) {
                warn!("Could not write AI cache: {e}");
            }
        }
        Err(e) => warn!("Could not serialize AI cache: {e}"),
    }
}

/// The stored conversation for a package, empty if none was held yet.
#[must_use]
pub fn cached_chat(pkg_id: &str) -> Vec<ChatTurn> {
    load_cache()
        .get(pkg_id)
        .map(|info| info.chat.clone())
        .unwrap_or_default()
}

/// Store a conversation, leaving any cached name/description intact.
pub fn save_chat(pkg_id: &str, chat: Vec<ChatTurn>) {
    let mut cache = load_cache();
    cache.entry(pkg_id.to_string()).or_default().chat = chat;
    save_cache(&cache);
}

/// Forget the conversation for a package. The cached name and description are
/// kept — those are facts about the package, not a conversation.
pub fn clear_chat(pkg_id: &str) {
    let mut cache = load_cache();
    if let Some(info) = cache.get_mut(pkg_id) {
        info.chat.clear();
        save_cache(&cache);
    }
}

fn proxy_url() -> String {
    std::env::var("UAD_AI_PROXY_URL").unwrap_or_else(|_| "http://127.0.0.1:6800".to_string())
}

/// One OpenAI-style chat completion. `None` on any failure: unreachable,
/// HTTP error (401 bad key, 502 every provider failed), or an empty reply.
fn completion(system: &str, user: &str, max_tokens: u32) -> Option<String> {
    let url = format!("{}/v1/chat/completions", proxy_url().trim_end_matches('/'));
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .build(),
    );
    let mut builder = agent.post(&url);
    if let Ok(key) = std::env::var("UAD_AI_PROXY_KEY") {
        builder = builder.header("Authorization", format!("Bearer {key}"));
    }
    let payload = serde_json::json!({
        "model": "auto",
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "max_tokens": max_tokens,
        "temperature": 0.2,
    });
    match builder.send_json(&payload) {
        Ok(mut resp) => {
            let val: serde_json::Value = resp.body_mut().read_json().ok()?;
            let content = val.pointer("/choices/0/message/content")?.as_str()?.trim();
            (!content.is_empty()).then(|| content.to_string())
        }
        Err(e) => {
            warn!("AI request failed: {e}");
            None
        }
    }
}

/// The JSON object inside a model reply, tolerating markdown fences or a
/// sentence of prose around it.
fn extract_json_object(reply: &str) -> Option<serde_json::Value> {
    let start = reply.find('{')?;
    let end = reply.rfind('}')?;
    let val: serde_json::Value = serde_json::from_str(reply.get(start..=end)?).ok()?;
    val.is_object().then_some(val)
}

/// Pull one package's entry out of a batch answer `{ "<id>": {…}, … }`.
/// Entries that don't parse, or come back with no name and no description,
/// are dropped (the caller keeps its fallback).
fn parse_batch_reply(reply: &str, ids: &[String]) -> AiCache {
    let Some(obj) = extract_json_object(reply) else {
        return AiCache::new();
    };
    ids.iter()
        .filter_map(|id| {
            let info: AiInfo = serde_json::from_value(obj.get(id)?.clone()).ok()?;
            (!info.is_empty()).then(|| (id.clone(), info))
        })
        .collect()
}

/// Ask for name, description, removal safety and category of a few packages
/// in one request.
fn enrich_chunk(ids: &[String]) -> AiCache {
    let categories = crate::category::Category::ALL
        .iter()
        .map(|c| format!("\"{}\"", c.label()))
        .collect::<Vec<_>>()
        .join(", ");
    let list = ids
        .iter()
        .map(|id| format!("- {id}"))
        .collect::<Vec<_>>()
        .join("\n");
    let prompt = format!(
        "Android package ids:\n{list}\n\n\
         Respond with ONLY a JSON object mapping each package id to an object with keys:\n\
         friendly_name: short human app name, e.g. \"Netflix\" (if unknown, a readable name from the id);\n\
         description: one concise sentence on what the app or service does;\n\
         safe_to_remove: exactly one of safe, caution, unsafe — whether REMOVING it risks \
         breaking the Android system, NOT whether the user wants it (a normal user-facing app \
         is safe; a component other apps depend on is caution; a core framework/service is unsafe);\n\
         category: exactly one of {categories} — what the package is FOR. A Samsung health \
         app is \"Medical & health\", not \"Phone maker\"; use \"Phone maker\", \
         \"Google services\" or \"Android system\" only for vendor plumbing with no \
         everyday purpose."
    );
    let system = "You are a terse Android package expert. Output only valid minified JSON, no prose, no markdown fences.";
    #[expect(clippy::cast_possible_truncation, reason = "ids per request is small")]
    let max_tokens = 120 * ids.len() as u32 + 100;
    completion(system, &prompt, max_tokens)
        .map_or_else(AiCache::new, |reply| parse_batch_reply(&reply, ids))
}

/// Ask the AI to enrich a single package id.
/// Returns `None` on any failure (endpoint down, bad JSON, empty answer).
#[must_use]
pub fn enrich_one(pkg_id: &str) -> Option<AiInfo> {
    enrich_chunk(&[pkg_id.to_string()]).remove(pkg_id)
}

/// Free-form chat turn.
/// `system` sets the assistant's role; `prompt` is the full user turn
/// (caller is responsible for embedding any package context and history).
/// Returns the assistant's reply, or `None` on failure.
#[must_use]
pub fn chat(system: &str, prompt: &str) -> Option<String> {
    completion(system, prompt, 600)
}

/// Enrich many package ids: [`IDS_PER_REQUEST`] per request, up to
/// `concurrency` requests at a time. Only successful lookups are returned.
#[must_use]
pub fn enrich_batch(ids: &[String], concurrency: usize) -> AiCache {
    let chunks: Vec<&[String]> = ids.chunks(IDS_PER_REQUEST).collect();
    let mut out = AiCache::new();
    for wave in chunks.chunks(concurrency.max(1)) {
        let results: Vec<AiCache> = std::thread::scope(|scope| {
            let handles: Vec<_> = wave
                .iter()
                .map(|chunk| scope.spawn(move || enrich_chunk(chunk)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        out.extend(results.into_iter().flatten());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::parse_batch_reply;

    fn ids() -> Vec<String> {
        vec!["com.dexcom.g7".into(), "com.example.x".into()]
    }

    #[test]
    fn parses_plain_and_fenced_replies() {
        let plain = r#"{"com.dexcom.g7":{"friendly_name":"Dexcom G7","description":"CGM app.","safe_to_remove":"safe","category":"Medical & health"}}"#;
        let got = parse_batch_reply(plain, &ids());
        assert_eq!(got["com.dexcom.g7"].friendly_name, "Dexcom G7");
        assert_eq!(got["com.dexcom.g7"].category, "Medical & health");
        assert!(!got.contains_key("com.example.x"));

        let fenced = format!("Here you go:\n```json\n{plain}\n```");
        assert_eq!(parse_batch_reply(&fenced, &ids()).len(), 1);
    }

    /// Hits the real endpoint: `cargo test -p uad-core live_enrich -- --ignored --nocapture`
    /// (needs `UAD_AI_PROXY_KEY`; the project `.envrc` provides it).
    #[test]
    #[ignore = "network: needs a running ai-switchboard"]
    fn live_enrich() {
        let ids: Vec<String> = [
            "com.dexcom.g7",
            "com.chase.sig.android",
            "com.android.traceur",
        ]
        .map(String::from)
        .to_vec();
        let got = super::enrich_batch(&ids, 1);
        for (id, info) in &got {
            println!(
                "{id}: {} | {} | {}",
                info.friendly_name, info.category, info.safe_to_remove
            );
        }
        assert!(!got.is_empty(), "no answer from the AI endpoint");
    }

    #[test]
    fn garbage_and_empty_entries_are_dropped() {
        assert!(parse_batch_reply("sorry, I can't", &ids()).is_empty());
        assert!(parse_batch_reply("{not json}", &ids()).is_empty());
        let empty = r#"{"com.dexcom.g7":{"friendly_name":"","description":""}}"#;
        assert!(parse_batch_reply(empty, &ids()).is_empty());
    }
}
