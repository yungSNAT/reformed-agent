//! The default home a server may start on without a profile choice.

use super::tests::{tree, with_clean_home};
use super::*;
use std::fs;

/// Each starting state and whether a server may start on the default home. Deciding
/// never changes the user's home, and `HERMES_HOME` names the default only when it may.
#[test]
fn a_server_starts_on_the_default_home_only_when_it_is_the_sole_home() {
    type Row = (&'static str, fn(&Path), bool);
    let rows: [Row; 12] = [
        ("nothing", |_| {}, true),
        (
            "an empty default",
            |h| fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap(),
            true,
        ),
        (
            "a default that a launch left without a profile",
            |h| {
                fs::create_dir_all(h.join(DEFAULT_HOME_DIR).join("logs")).unwrap();
                fs::write(h.join(DEFAULT_HOME_DIR).join("SOUL.md"), "starter").unwrap();
            },
            true,
        ),
        (
            "only USERPROFILE, as on Windows",
            |h| {
                std::env::remove_var("HOME");
                std::env::set_var("USERPROFILE", h);
            },
            true,
        ),
        (
            "a file named like upstream's home",
            |h| fs::write(h.join(UPSTREAM_HOME_DIR), "").unwrap(),
            true,
        ),
        (
            "keys in the default",
            |h| {
                fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
                fs::write(h.join(DEFAULT_HOME_DIR).join(".env"), "KEY=1").unwrap();
            },
            false,
        ),
        (
            "2 named profiles in the default",
            |h| {
                fs::create_dir_all(h.join(DEFAULT_HOME_DIR).join("profiles/work")).unwrap();
                fs::create_dir_all(h.join(DEFAULT_HOME_DIR).join("profiles/home")).unwrap();
            },
            false,
        ),
        (
            "upstream's home",
            |h| fs::create_dir(h.join(UPSTREAM_HOME_DIR)).unwrap(),
            false,
        ),
        (
            "an empty earlier home",
            |h| fs::create_dir(h.join(EARLIER_HOME_DIR)).unwrap(),
            false,
        ),
        (
            "another installation beside an empty default",
            |h| {
                fs::create_dir(h.join(DEFAULT_HOME_DIR)).unwrap();
                fs::create_dir(h.join(".Reformed-Agent-work")).unwrap();
            },
            false,
        ),
        (
            "a home variable",
            |h| std::env::set_var("REFORMED_AGENT_HOME", h.join("chosen")),
            false,
        ),
        (
            "an unlistable user home",
            |h| std::env::set_var("HOME", h.join("missing")),
            false,
        ),
    ];
    #[cfg(unix)]
    let linked: [Row; 1] = [(
        "a dangling link named like upstream's home",
        |h| std::os::unix::fs::symlink(h.join("gone"), h.join(UPSTREAM_HOME_DIR)).unwrap(),
        false,
    )];
    #[cfg(not(unix))]
    let linked: [Row; 0] = [];
    let mut wrong = Vec::new();
    for (state, setup, want) in rows.into_iter().chain(linked) {
        with_clean_home(|h| {
            setup(h);
            let before = tree(h);
            let got = select_sole_default_home();
            let named = std::env::var_os("HERMES_HOME").map(PathBuf::from);
            let want_named = want.then(|| h.join(DEFAULT_HOME_DIR));
            if got != want || named != want_named {
                wrong.push(format!("{state}: got {got} naming {named:?}"));
            }
            if tree(h) != before {
                wrong.push(format!("{state}: the user's home changed"));
            }
        });
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn a_profile_choice_names_the_homes_beside_the_default() {
    with_clean_home(|h| {
        let plain = profile_choice_message();
        assert!(!plain.contains("Other homes"), "{plain}");
        for name in [
            UPSTREAM_HOME_DIR,
            EARLIER_HOME_DIR,
            ".reformed-agent-work",
            DEFAULT_HOME_DIR,
        ] {
            fs::create_dir(h.join(name)).unwrap();
        }
        let message = profile_choice_message();
        assert!(message.starts_with(&plain), "{message}");
        assert!(
            message.ends_with(&format!(
                " Other homes in {}: .hermes, .reformed-agent-work.",
                h.display()
            )),
            "{message}"
        );
        // The earlier home's own hint names it twice; the list does not repeat it.
        assert_eq!(message.matches(EARLIER_HOME_DIR).count(), 2, "{message}");
    });
}
