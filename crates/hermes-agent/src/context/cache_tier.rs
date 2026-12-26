// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `prompt_caching.cache_ttl: auto`: a chat a person types into moves to the
//! 1-hour cache tier at its first run after its 5-minute entry expired, and
//! stays there; sub-agents and machine-paced platforms stay on `5m`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use hermes_config::PromptCacheTtl;

use super::tool_result_prune::{cache_expired, touch_clock};

/// Platforms a program paces, which `auto` keeps on `5m`: upstream's
/// machine-paced session sources plus `http`, this port's API server.
const MACHINE_PACED_PLATFORMS: &[&str] = &[
    "subagent",
    "cron",
    "oneshot",
    "webhook",
    "kanban",
    "api",
    "api_server",
    "tool",
    "batch",
    "curator",
    "a2a",
    "msgraph_webhook",
    "gateway_hygiene",
    "http",
];

/// Sessions whose `auto` tier moved to `1h`, with when. Bounded like the
/// cache clock: past its limit the oldest goes, and starts on `5m` again.
static UPGRADED: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn upgraded() -> MutexGuard<'static, HashMap<String, Instant>> {
    UPGRADED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A chat a person types into: not a sub-agent and not a machine-paced
/// platform. No platform is the CLI.
pub fn human_paced(platform: Option<&str>, delegate_depth: u32) -> bool {
    let platform = platform.unwrap_or("cli").trim().to_ascii_lowercase();
    delegate_depth == 0 && !MACHINE_PACED_PLATFORMS.contains(&platform.as_str())
}

/// The tier in force. Only the Anthropic provider writes a `ttl` on its
/// markers, so any other is on `5m`. `auto` is `1h` once a human-paced
/// session upgraded (see [`upgrade_after_pause`]), else `5m`.
pub fn effective(
    configured: PromptCacheTtl,
    anthropic: bool,
    human_paced: bool,
    session_id: Option<&str>,
) -> PromptCacheTtl {
    if !anthropic {
        return PromptCacheTtl::FiveMinutes;
    }
    match configured {
        PromptCacheTtl::Auto if human_paced && session_id.is_some_and(is_upgraded) => {
            PromptCacheTtl::OneHour
        }
        PromptCacheTtl::Auto => PromptCacheTtl::FiveMinutes,
        ttl => ttl,
    }
}

/// Run start under `auto`: a human-paced session whose 5-minute entry
/// expired (the person paused) asks for `1h` from now on, as upstream does.
/// A 1h write costs 2x input against 1.25x for 5m and pays only across such
/// pauses.
pub fn upgrade_after_pause(
    configured: PromptCacheTtl,
    human_paced: bool,
    session_id: Option<&str>,
) {
    let Some(session_id) = session_id.filter(|_| configured == PromptCacheTtl::Auto && human_paced)
    else {
        return;
    };
    let five_minutes = Duration::from_secs(PromptCacheTtl::FiveMinutes.seconds());
    if cache_expired(session_id, five_minutes) {
        mark_upgraded_at(session_id, Instant::now());
    }
}

fn mark_upgraded_at(session_id: &str, at: Instant) {
    touch_clock(&mut upgraded(), session_id, at);
}

/// True when `session_id`'s `auto` tier moved to `1h`.
pub fn is_upgraded(session_id: &str) -> bool {
    upgraded().contains_key(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::tool_result_prune::{
        record_cache_touch, record_cache_touch_at, CLOCK_SESSIONS_MAX,
    };
    use hermes_config::PromptCacheTtl::{Auto, FiveMinutes, OneHour};

    fn ago(secs: u64) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(secs))
            .expect("clock")
    }

    #[test]
    fn only_a_chat_at_the_top_level_on_a_person_paced_platform_is_human_paced() {
        for platform in [None, Some("cli"), Some("telegram"), Some(" Discord ")] {
            assert!(human_paced(platform, 0), "{platform:?}");
            assert!(!human_paced(platform, 1), "{platform:?}");
        }
        for platform in [
            "subagent",
            "cron",
            "oneshot",
            "webhook",
            "kanban",
            "api",
            "api_server",
            "tool",
            "batch",
            "curator",
            "a2a",
            "msgraph_webhook",
            "gateway_hygiene",
            "http",
            " Cron ",
        ] {
            assert!(!human_paced(Some(platform), 0), "{platform}");
        }
    }

    #[test]
    fn auto_moves_only_a_paused_human_paced_chat_to_one_hour() {
        let paused = Some("tier-paused");
        record_cache_touch_at("tier-paused", ago(301));
        upgrade_after_pause(Auto, true, paused);
        assert!(is_upgraded("tier-paused"));
        assert_eq!(effective(Auto, true, true, paused), OneHour);
        assert_eq!(effective(Auto, false, true, paused), FiveMinutes);
        assert_eq!(effective(Auto, true, false, paused), FiveMinutes);
        assert_eq!(effective(Auto, true, true, None), FiveMinutes);
        // Pins hold on Anthropic; every tier is 5m on any other provider.
        assert_eq!(effective(OneHour, true, false, None), OneHour);
        assert_eq!(effective(FiveMinutes, true, true, paused), FiveMinutes);
        assert_eq!(effective(OneHour, false, true, None), FiveMinutes);

        // A warm chat, a machine-paced one, a pinned tier and a run without a
        // session id never upgrade.
        record_cache_touch("tier-warm");
        upgrade_after_pause(Auto, true, Some("tier-warm"));
        assert!(!is_upgraded("tier-warm"));
        record_cache_touch_at("tier-machine", ago(301));
        upgrade_after_pause(Auto, false, Some("tier-machine"));
        upgrade_after_pause(FiveMinutes, true, Some("tier-machine"));
        upgrade_after_pause(OneHour, true, Some("tier-machine"));
        assert!(!is_upgraded("tier-machine"));
        upgrade_after_pause(Auto, true, None);
    }

    #[test]
    fn upgraded_sessions_are_bounded_like_the_cache_clock() {
        let oldest = ago(301);
        mark_upgraded_at("tier-oldest", oldest);
        for i in 0..CLOCK_SESSIONS_MAX {
            let at = oldest + Duration::from_nanos(i as u64 + 1);
            mark_upgraded_at(&format!("tier-fill-{i}"), at);
        }
        assert!(!is_upgraded("tier-oldest"), "the oldest goes first");
        let newest = format!("tier-fill-{}", CLOCK_SESSIONS_MAX - 1);
        assert!(is_upgraded(&newest));
        assert!(upgraded().len() <= CLOCK_SESSIONS_MAX);
    }
}
