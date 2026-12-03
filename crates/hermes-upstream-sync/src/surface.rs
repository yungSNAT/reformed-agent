//! The CLI-surface comparison the worker runs after a sync (`rust_fn_block`
//! to `compute_cli_surface_drift` in the script): the top-level commands
//! and per-command actions read from `hermes-cli`'s Rust source, and which
//! of upstream's this fork lacks.
//!
//! The patterns are the script's. `S` stands for Python's `\s`, which also
//! matches the separators U+001C to U+001F.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use hermes_py::Py;
use regex::Regex;

const S: &str = r"[\s\x1C-\x1F]";

static NEXT_FN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?m)^(?:pub{S}+)?(?:async{S}+)?fn{S}+[A-Za-z0-9_]+"
    ))
    .unwrap()
});
static UNWRAP_OR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"unwrap_or\("([A-Za-z0-9_-]+)"\)"#).unwrap());
static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([A-Za-z0-9_-]+)""#).unwrap());
static VARIANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?m)^{S}{{4}}([A-Z][A-Za-z0-9_]*){S}*(?:\{{|,)")).unwrap()
});

/// What `collect_cli_surface` gathers from one Git ref.
pub struct CliSurface {
    pub top_level: Vec<String>,
    pub actions: BTreeMap<String, Vec<String>>,
}

/// The source from the line declaring `fn <fn_name>` (optionally `pub`
/// and `async`, unindented) to the next such declaration or the end.
pub fn rust_fn_block<'a>(source: &'a str, fn_name: &str) -> Option<&'a str> {
    let name = regex::escape(fn_name);
    let start = Regex::new(&format!(r"(?m)^(?:pub{S}+)?(?:async{S}+)?fn{S}+{name}\b"))
        .expect("an escaped name is a valid pattern")
        .find(source)?;
    let end = NEXT_FN
        .find_at(source, start.end())
        .map_or(source.len(), |m| m.start());
    Some(&source[start.start()..end])
}

/// The action names a command handler matches on: `unwrap_or("<name>")`
/// anywhere in it, and each quoted name on a match-arm line starting
/// `Some(`, `None` or `"`. Sorted, without duplicates.
pub fn extract_actions_from_rust_fn(source: &str, fn_name: &str) -> Vec<String> {
    let Some(block) = rust_fn_block(source, fn_name) else {
        return Vec::new();
    };
    let mut actions: BTreeSet<&str> = UNWRAP_OR
        .captures_iter(block)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    // Python's `splitlines()` boundaries; the empty piece `split` leaves
    // inside `\r\n` has no arm to find.
    let lines = block.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ]);
    for line in lines.map(hermes_py::strip) {
        if line.contains("=>")
            && (line.starts_with("Some(") || line.starts_with("None") || line.starts_with('"'))
        {
            actions.extend(
                QUOTED
                    .captures_iter(line)
                    .map(|c| c.get(1).unwrap().as_str()),
            );
        }
    }
    actions.into_iter().map(str::to_string).collect()
}

/// The kebab-case names of the variants of the `Commands` enum in
/// `cli.rs`: each line indented by 4 spaces whose name is followed by `{`
/// or `,`. Sorted, without duplicates.
pub fn extract_top_level_cli_commands(cli_source: &str) -> Vec<String> {
    let names: BTreeSet<String> = VARIANT
        .captures_iter(cli_source)
        .map(|c| camel_to_kebab(c.get(1).unwrap().as_str()))
        .collect();
    names.into_iter().collect()
}

/// `HTTPServer` to `h-t-t-p-server`: a hyphen before each capital but the
/// first. The names reaching it are ASCII.
fn camel_to_kebab(name: &str) -> String {
    let mut out = String::new();
    for (idx, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() && idx > 0 {
            out.push('-');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// What upstream has that `local` lacks (and the reverse, for the record),
/// as the dict the script writes into its artifact. Drift is a missing
/// top-level command or a missing action; extra local ones are not.
pub fn compute_cli_surface_drift(local: &CliSurface, upstream: &CliSurface) -> Py {
    fn diff<'a>(a: &BTreeSet<&'a str>, b: &BTreeSet<&'a str>) -> Vec<&'a str> {
        a.difference(b).copied().collect()
    }
    fn set(items: Option<&Vec<String>>) -> BTreeSet<&str> {
        items.into_iter().flatten().map(String::as_str).collect()
    }
    let local_top = set(Some(&local.top_level));
    let upstream_top = set(Some(&upstream.top_level));
    let top_missing = diff(&upstream_top, &local_top);
    let commands: BTreeSet<&String> = local
        .actions
        .keys()
        .chain(upstream.actions.keys())
        .collect();
    let mut per_command = Vec::new();
    let mut missing_total = 0;
    for command in commands {
        let local_actions = set(local.actions.get(command));
        let upstream_actions = set(upstream.actions.get(command));
        let missing = diff(&upstream_actions, &local_actions);
        let extra = diff(&local_actions, &upstream_actions);
        if !missing.is_empty() || !extra.is_empty() {
            missing_total += missing.len();
            per_command.push((
                command.clone(),
                Py::dict([
                    ("missing_in_local", Py::strs(missing)),
                    ("extra_in_local", Py::strs(extra)),
                ]),
            ));
        }
    }
    Py::dict([
        (
            "has_drift",
            Py::Bool(!top_missing.is_empty() || missing_total > 0),
        ),
        (
            "top_level",
            Py::dict([
                ("missing_in_local", Py::strs(top_missing)),
                ("extra_in_local", Py::strs(diff(&local_top, &upstream_top))),
            ]),
        ),
        ("actions", Py::Dict(per_command)),
        ("missing_action_count", Py::from(missing_total)),
    ])
}
