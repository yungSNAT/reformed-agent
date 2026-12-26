// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Who a bot answers, when more than one settings file says so.

use serde_yaml::{Mapping, Value as Yaml};

use super::drop_null;
use crate::loader::{discord_allow_from, json_value_to_string_list};
use crate::PlatformConfig;

/// The names of the list of people a bot answers. It lets in everybody on any of them.
const USER_LISTS: [&str; 5] = [
    "allowed_users",
    "allow_from",
    "allowed_user_ids",
    "allowed_senders",
    "allowed_accounts",
];

/// Whether a platform block, or the `extra` block in it, names somebody the bot answers.
fn names_users(block: &Mapping) -> bool {
    let nested = block.get("extra").and_then(Yaml::as_mapping);
    [Some(block), nested].into_iter().flatten().any(|block| {
        let lists = USER_LISTS.iter().filter_map(|name| block.get(name));
        lists
            .filter_map(|list| serde_json::to_value(list).ok())
            .filter_map(|list| json_value_to_string_list(&list))
            .any(|users| !users.is_empty())
    })
}

/// Removes the users of a platform from `said` when `file` names its own under any name, so that
/// somebody a higher file leaves out is not let in.
pub(super) fn leave_old_users(said: &mut Mapping, file: &Mapping) {
    let (Some(Yaml::Mapping(platforms)), Some(Yaml::Mapping(above))) =
        (said.get_mut("platforms"), file.get("platforms"))
    else {
        return;
    };
    for (platform, block) in above {
        let Some(Yaml::Mapping(below)) = platforms.get_mut(platform) else {
            continue;
        };
        if !block.as_mapping().is_some_and(names_users) {
            continue;
        }
        for name in USER_LISTS {
            below.remove(name);
            if let Some(Yaml::Mapping(nested)) = below.get_mut("extra") {
                nested.remove(name);
            }
        }
    }
}

/// Puts the users a Discord block names under `allow_from` in `allowed_users`, as the bot lets in
/// both. An empty list says nothing: over the list of another file it would let everybody in.
pub(super) fn use_one_user_list(discord: &mut Mapping) {
    drop_null(discord, "allowed_users");
    // The types refuse a block that does not read.
    let Ok(read) = serde_yaml::from_value::<PlatformConfig>(Yaml::Mapping(discord.clone())) else {
        return;
    };
    let named = discord_allow_from(&read).or_else(|| {
        let direct = read.extra.get("allow_from")?;
        json_value_to_string_list(direct)
    });
    let users = [read.allowed_users, named.unwrap_or_default()].concat();
    discord.remove("allow_from");
    discord.remove("allowed_users");
    if !users.is_empty() {
        discord.insert("allowed_users".into(), users.into());
    }
}
