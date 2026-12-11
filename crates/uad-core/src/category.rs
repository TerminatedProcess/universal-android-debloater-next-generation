//! What a package is *for* (Medical, Finance, Communication, …), used to group
//! the package list so a short group can be read at a glance.
//!
//! Two sources, in order of preference:
//! 1. the AI enrichment ([`crate::ai`]), which picks one [`Category`] by name;
//! 2. [`guess`], offline keyword rules on the package id plus the UAD list it
//!    belongs to — instant, and the fallback whenever the AI is unavailable.

use crate::uad_lists::UadList;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Category {
    Medical,
    Finance,
    Communication,
    Social,
    Media,
    Shopping,
    Navigation,
    Productivity,
    Google,
    Manufacturer,
    Carrier,
    System,
    #[default]
    Other,
}

impl Category {
    /// Display order of the groups: everyday purposes first, plumbing last.
    pub const ALL: [Self; 13] = [
        Self::Medical,
        Self::Finance,
        Self::Communication,
        Self::Social,
        Self::Media,
        Self::Shopping,
        Self::Navigation,
        Self::Productivity,
        Self::Google,
        Self::Manufacturer,
        Self::Carrier,
        Self::System,
        Self::Other,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Medical => "Medical & health",
            Self::Finance => "Finance",
            Self::Communication => "Communication",
            Self::Social => "Social",
            Self::Media => "Media & entertainment",
            Self::Shopping => "Shopping",
            Self::Navigation => "Navigation & travel",
            Self::Productivity => "Productivity & tools",
            Self::Google => "Google services",
            Self::Manufacturer => "Phone maker",
            Self::Carrier => "Carrier",
            Self::System => "Android system",
            Self::Other => "Other",
        }
    }

    /// Parse the AI's answer. Accepts the label or any one of its words
    /// (case-insensitive), e.g. `"Medical"`, `"medical & health"`, `"health"`.
    /// Unknown text -> `None`, so the caller keeps the rule-based guess.
    #[must_use]
    pub fn from_ai(answer: &str) -> Option<Self> {
        let a = answer.trim().to_ascii_lowercase();
        if a.is_empty() {
            return None;
        }
        Self::ALL
            .into_iter()
            .find(|c| c.label().to_ascii_lowercase() == a)
            .or_else(|| {
                Self::ALL.into_iter().find(|c| {
                    c.label()
                        .to_ascii_lowercase()
                        .split(|ch: char| !ch.is_ascii_alphanumeric())
                        .any(|w| w.len() > 3 && w == a)
                })
            })
            .or(match a.as_str() {
                "oem" | "manufacturer" | "samsung" => Some(Self::Manufacturer),
                "google" => Some(Self::Google),
                "system" | "android" => Some(Self::System),
                _ => None,
            })
    }
}

impl std::fmt::Display for Category {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Keyword rules, checked in order against the lower-cased package id. The
/// first hit wins, so specific purposes come before broad vendor buckets.
const RULES: &[(Category, &[&str])] = &[
    (
        Category::Medical,
        &[
            "health",
            "dexcom",
            "medical",
            "medic",
            "fitness",
            "glucose",
            "diabet",
            "libre",
            "insulin",
            "pharma",
            "pharmacy",
            "hearing",
            "cochlear",
            "doctor",
            "clinic",
            "hospital",
            "heart",
            "sleep",
            "mychart",
            "telehealth",
        ],
    ),
    (
        Category::Finance,
        &[
            "bank",
            "wallet",
            ".pay",
            "pay.",
            "paypal",
            "venmo",
            "cashapp",
            "squareup",
            "finance",
            "credit",
            "invest",
            "trading",
            "crypto",
            "coinbase",
            "chase",
            "wellsfargo",
            "bofa",
            "capitalone",
            "amex",
            "fidelity",
            "schwab",
            "robinhood",
            "zelle",
            "insurance",
        ],
    ),
    (
        Category::Communication,
        &[
            "messag",
            "sms",
            "mms",
            "dialer",
            "telecom",
            "phone",
            "contacts",
            "incallui",
            "mail",
            "outlook",
            "gmail",
            "whatsapp",
            "telegram",
            "signal",
            "thoughtcrime",
            "skype",
            "zoom",
            "teams",
            "slack",
            "discord",
            "voicemail",
            ".rcs",
            ".ims",
        ],
    ),
    (
        Category::Social,
        &[
            "facebook",
            "katana",
            "instagram",
            "twitter",
            "tiktok",
            "musically",
            "snapchat",
            "reddit",
            "linkedin",
            "pinterest",
            "threads",
            "mastodon",
            "tumblr",
        ],
    ),
    (
        Category::Media,
        &[
            "youtube", "netflix", "spotify", "music", "video", "player", "media", ".tv", "podcast",
            "radio", "gallery", "photo", "camera", "hulu", "disney", "twitch", "audible", "kindle",
        ],
    ),
    (
        Category::Shopping,
        &[
            "shop",
            "amazon",
            "ebay",
            "temu",
            "aliexpress",
            "walmart",
            "etsy",
            "costco",
        ],
    ),
    (
        Category::Navigation,
        &[
            "maps",
            "navigation",
            "waze",
            "gps",
            "uber",
            "lyft",
            "transit",
            "travel",
            "airline",
            "booking",
            "airbnb",
            "weather",
        ],
    ),
    (
        Category::Productivity,
        &[
            "docs",
            "sheets",
            "slides",
            "office",
            "drive",
            "onedrive",
            "skydrive",
            "notes",
            "calendar",
            "calculator",
            "clock",
            "files",
            "explore",
            "xplore",
            "pdf",
            "scanner",
            "keep",
            "todo",
            "task",
            "print",
            "browser",
            "chrome",
            "firefox",
            "translate",
        ],
    ),
    (
        Category::Carrier,
        &[
            "tmobile", "t-mobile", "verizon", "vzw", "att.", "sprint", "carrier",
        ],
    ),
];

/// Offline best guess. `list` is the package's UAD list (vendor buckets are a
/// good proxy for system packages that no keyword matched).
#[must_use]
pub fn guess(pkg_id: &str, list: UadList) -> Category {
    let id = pkg_id.to_ascii_lowercase();
    if let Some((cat, _)) = RULES
        .iter()
        .find(|(_, words)| words.iter().any(|w| id.contains(w)))
    {
        return *cat;
    }
    match list {
        UadList::Google => Category::Google,
        UadList::Oem => Category::Manufacturer,
        UadList::Carrier => Category::Carrier,
        UadList::Aosp => Category::System,
        _ if id.starts_with("com.google.") => Category::Google,
        _ if id.starts_with("com.samsung.") || id.starts_with("com.sec.") => Category::Manufacturer,
        _ if id.starts_with("com.android.") || id.starts_with("android.") => Category::System,
        _ => Category::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::{Category, guess};
    use crate::uad_lists::UadList;

    #[test]
    fn rules_pick_purpose_before_vendor() {
        assert_eq!(guess("com.dexcom.g7", UadList::Unlisted), Category::Medical);
        assert_eq!(
            guess(
                "com.google.android.healthconnect.controller",
                UadList::Google
            ),
            Category::Medical
        );
        assert_eq!(
            guess("com.chase.sig.android", UadList::Unlisted),
            Category::Finance
        );
        assert_eq!(
            guess("com.samsung.android.messaging", UadList::Oem),
            Category::Communication
        );
        assert_eq!(
            guess("com.facebook.katana", UadList::Misc),
            Category::Social
        );
        assert_eq!(
            guess("com.lonelycatgames.Xplore", UadList::Unlisted),
            Category::Productivity
        );
    }

    #[test]
    fn vendor_buckets_catch_the_rest() {
        assert_eq!(
            guess("com.sec.android.app.uwbtest", UadList::Oem),
            Category::Manufacturer
        );
        assert_eq!(
            guess("com.android.traceur", UadList::Aosp),
            Category::System
        );
        assert_eq!(
            guess("com.google.android.gsf", UadList::Unlisted),
            Category::Google
        );
        assert_eq!(
            guess("org.example.thing", UadList::Unlisted),
            Category::Other
        );
        // Substring traps the rules must not fall into.
        assert_eq!(
            guess("com.android.calculator2", UadList::Aosp),
            Category::Productivity
        );
        assert_eq!(
            guess("com.android.backup.restore", UadList::Aosp),
            Category::System
        );
    }

    #[test]
    fn ai_answers_parse_loosely() {
        assert_eq!(
            Category::from_ai("Medical & health"),
            Some(Category::Medical)
        );
        assert_eq!(Category::from_ai(" medical "), Some(Category::Medical));
        assert_eq!(Category::from_ai("FINANCE"), Some(Category::Finance));
        assert_eq!(
            Category::from_ai("Phone maker"),
            Some(Category::Manufacturer)
        );
        assert_eq!(Category::from_ai("oem"), Some(Category::Manufacturer));
        assert_eq!(Category::from_ai("banana"), None);
        assert_eq!(Category::from_ai(""), None);
    }
}
