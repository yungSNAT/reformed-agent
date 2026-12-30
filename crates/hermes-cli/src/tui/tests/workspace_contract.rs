// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::time::Instant;

use hermes_core::Message;

use super::*;
use crate::tui::tests::build_test_app;
use crate::tui::{PickerModal, Theme};

const WAIT: Duration = Duration::from_secs(10);

fn workspace(folder: &str, branch: &str) -> Workspace {
    let place = Place {
        folder: folder.to_string(),
        branch: branch.to_string(),
        ..Place::default()
    };
    Workspace {
        place,
        ..Workspace::default()
    }
}

#[test]
fn the_folder_and_the_branch_are_read_without_starting_git() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("proj");
    let deep = project.join("src");
    fs::create_dir_all(&deep).unwrap();
    let at = |folder: &Path| Place::at(folder, home.path());
    assert_eq!(at(home.path()).folder, "~");
    let name = format!("~{MAIN_SEPARATOR}proj{MAIN_SEPARATOR}src");
    assert_eq!(at(&deep).folder, name);
    assert_eq!(at(&deep).branch, "");
    let outside = Place::at(&deep, &home.path().join("other"));
    assert_eq!(outside.folder, deep.display().to_string());
    assert_eq!(at(Path::new("")), Place::default());

    let git = project.join(".git");
    fs::create_dir(&git).unwrap();
    // No `HEAD`, a branch, no branch checked out, and a store that keeps the branch elsewhere.
    assert_eq!(at(&deep).branch, "");
    for (head, branch) in [
        ("ref: refs/heads/fix/\u{1b}[31mred\u{202e}\n", "fix/red"),
        ("0123456789abcdef0123456789abcdef01234567\n", ""),
        ("ref: refs/heads/.invalid\n", ""),
    ] {
        fs::write(git.join("HEAD"), head).unwrap();
        assert_eq!(at(&deep).branch, branch, "{head:?}");
        assert_eq!(at(&project).branch, branch, "{head:?}");
    }

    let linked = git.join("worktrees").join("side");
    fs::create_dir_all(&linked).unwrap();
    fs::write(linked.join("HEAD"), "ref: refs/heads/side\n").unwrap();
    let side = home.path().join("side");
    fs::create_dir(&side).unwrap();
    for (pointer, branch) in [
        ("gitdir: ../proj/.git/worktrees/side\n".to_string(), "side"),
        (format!("gitdir: {}\n", linked.display()), "side"),
        ("gitdir: ../gone\n".to_string(), ""),
        ("not a pointer".to_string(), ""),
    ] {
        fs::write(side.join(".git"), &pointer).unwrap();
        assert_eq!(at(&side).branch, branch, "{pointer:?}");
    }
}

#[test]
fn the_border_title_fits_its_room() {
    let title = |folder: &str, branch: &str, width| {
        let line = workspace(folder, branch).border_title(width);
        assert_eq!(line.alignment, Some(ratatui::layout::Alignment::Right));
        line.to_string()
    };
    assert_eq!(title("~/proj", "main", 80), " ~/proj (main) ");
    assert_eq!(title("~/proj", "", 80), " ~/proj ");
    assert_eq!(title("", "main", 80), "");
    // The left title and the corners need the other 28 columns.
    assert_eq!(title("~/proj", "main", 56), " ~/proj (main) ");
    assert_eq!(title("~/proj", "main", 55), "");
    assert_eq!(title("~/proj", "main", 0), "");
    let folder = "~/one/two/three/four/five";
    let branch = "feature/long-branch-name";
    let long = " …/two/three/four/five (…ong-branch-name) ";
    assert_eq!(title(folder, branch, 200), long);
    assert_eq!(title(folder, branch, 68), long);
    assert_eq!(
        title(folder, branch, 58),
        " …/four/five (…ong-branch-name) "
    );
}

#[test]
fn the_folder_is_the_one_that_diff_and_the_file_tools_work_in() {
    if !crate::isolated_test_profile::enter(
        "tui::workspace::tests::the_folder_is_the_one_that_diff_and_the_file_tools_work_in",
    ) {
        return;
    }
    let home = std::env::current_dir().unwrap();
    for (folder, branch) in [("here", "main"), ("work", "topic")] {
        fs::create_dir_all(home.join(folder).join(".git")).unwrap();
        let head = format!("ref: refs/heads/{branch}\n");
        fs::write(home.join(folder).join(".git/HEAD"), head).unwrap();
    }
    let here = home.join("here");
    std::env::set_current_dir(&here).unwrap();
    let read = || {
        let session = ("one".to_string(), home.clone());
        let place = Place::read(&session, &Place::default());
        (place.folder, place.branch)
    };
    let shown = |folder: &Path, branch: &str| {
        let place = Place::at(folder, &hermes_config::user_home_dir());
        (place.folder, branch.to_string())
    };
    assert_eq!(read(), shown(&here, "main"));
    let work = home.join("work");
    for (value, folder, branch) in [
        (work.as_path(), &work, "topic"),
        (Path::new("../work"), &work, "topic"),
        (Path::new("."), &here, "main"),
        (Path::new(""), &here, "main"),
        (Path::new("gone"), &here.join("gone"), "main"),
    ] {
        std::env::set_var("TERMINAL_CWD", value);
        assert_eq!(read(), shown(folder, branch), "{value:?}");
    }
}

fn next(found: &Receiver<Place>) -> Place {
    found.recv_timeout(WAIT).expect("a changed place")
}

#[test]
fn the_reader_sends_changes_only_and_ends_with_the_interface() {
    if !crate::isolated_test_profile::enter(
        "tui::workspace::tests::the_reader_sends_changes_only_and_ends_with_the_interface",
    ) {
        return;
    }
    let home = std::env::current_dir().unwrap();
    let store = SessionPersistence::new(&home);
    let save = |session: &str, title: &str| {
        let message = [Message::user("hello")];
        store
            .persist_session(session, &message, None, Some("cli"), Some(title), None)
            .unwrap();
    };
    save("one", "Garden\u{1b}]0;gone\u{7} plan");
    let (sessions, asked) = channel();
    let (sender, found) = channel();
    let reader = std::thread::spawn(move || {
        read_changes(Duration::from_millis(1), &asked, &sender);
    });
    // Nothing is asked for yet, so this can come first.
    sessions.send(("one".to_string(), home.clone())).unwrap();
    let mut place = next(&found);
    if place.session.is_empty() {
        place = next(&found);
    }
    let expected = Place {
        folder: Place::at(&home, &hermes_config::user_home_dir()).folder,
        session: "one".to_string(),
        title: "Garden plan".to_string(),
        ..Place::default()
    };
    assert_eq!(place, expected);

    fs::create_dir(home.join(".git")).unwrap();
    fs::write(home.join(".git/HEAD.new"), "ref: refs/heads/main\n").unwrap();
    fs::rename(home.join(".git/HEAD.new"), home.join(".git/HEAD")).unwrap();
    assert_eq!(next(&found).branch, "main");
    assert!(store.update_session_title("one", "Pond plan").unwrap());
    assert_eq!(next(&found).title, "Pond plan");
    assert_eq!(
        found.recv_timeout(Duration::from_millis(100)),
        Err(RecvTimeoutError::Timeout)
    );

    // The title stays when it cannot be read again, but not for another session.
    let broken = home.join("broken");
    let unreadable = SessionPersistence::new(&broken);
    fs::create_dir_all(unreadable.db_path()).unwrap();
    assert!(unreadable.get_session_title("one").is_err());
    sessions.send(("one".to_string(), broken.clone())).unwrap();
    sessions.send(("two".to_string(), broken)).unwrap();
    let place = next(&found);
    assert_eq!((place.session.as_str(), place.title.as_str()), ("two", ""));

    sessions.send(("unsaved".to_string(), home)).unwrap();
    let place = next(&found);
    assert_eq!(
        (place.session.as_str(), place.title.as_str()),
        ("unsaved", "")
    );
    drop(sessions);
    reader.join().unwrap();
}

#[test]
fn the_border_and_the_tab_follow_the_session() {
    if !crate::isolated_test_profile::enter(
        "tui::workspace::tests::the_border_and_the_tab_follow_the_session",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.current_model = "vendor/model-1\u{1b}[2J\n".to_string();
    let long = "Plan of the garden and of the pond";
    SessionPersistence::new(&app.state_root)
        .persist_session(
            &app.session_id,
            &[Message::user("hello")],
            None,
            Some("cli"),
            Some(long),
            None,
        )
        .unwrap();
    let mut state = TuiState::default();
    let border = |app: &App, state: &mut TuiState| -> String {
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let theme = Theme::default_theme();
        terminal
            .draw(|frame| crate::tui::render(frame, app, state, &theme))
            .unwrap();
        let row = &terminal.backend().buffer().content()[80..160];
        row.iter().map(|cell| cell.symbol()).collect()
    };
    assert!(border(&app, &mut state).starts_with("┌ Conversation ─"));
    assert!(border(&app, &mut state).ends_with("──┐"));
    assert_eq!(tab_title(&app, &state), "✓ model-1");

    let poll = |app: &App, state: &mut TuiState| {
        let started = Instant::now();
        while !state.workspace.poll(app) {
            assert!(started.elapsed() < WAIT, "the reader found nothing");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    poll(&app, &mut state);
    assert!(border(&app, &mut state).starts_with("┌ Conversation ─"));
    let folder = Place::at(
        &std::env::current_dir().unwrap(),
        &hermes_config::user_home_dir(),
    );
    let folder = keep_end(&folder.folder, 24);
    let title = state.workspace.border_title(80).to_string();
    assert!(title.contains(folder.trim_start_matches('…')), "{title}");
    assert!(border(&app, &mut state).ends_with(&format!("─{title}┐")));
    let named = format!("Plan of the garden and of t… · model-1 · {folder}");
    assert_eq!(tab_title(&app, &state), format!("✓ {named}"));
    assert!(!state.workspace.poll(&app));

    state.processing = true;
    assert_eq!(tab_title(&app, &state), format!("⏳ {named}"));
    let prompt = "Rake now?".to_string();
    let question = PickerKind::InteractiveQuestion { prompt };
    state.modal = Some(PickerModal::new(question, "Question", Vec::new()));
    assert_eq!(tab_title(&app, &state), format!("⚠ {named}"));
    state.modal = Some(PickerModal::new(PickerKind::Skin, "Skins", Vec::new()));
    assert_eq!(tab_title(&app, &state), format!("⏳ {named}"));
    state.modal = None;
    let params = serde_json::json!({"command": "chmod 777 fixture"});
    let (request, _answered) = crate::app::ApprovalRequest::new(params, "/srv".to_string());
    state.approvals.push(request);
    assert_eq!(tab_title(&app, &state), format!("⚠ {named}"));

    // The earlier session's title goes at once, before the reader answers.
    app.session_id = "another".to_string();
    assert_eq!(tab_title(&app, &state), format!("⚠ model-1 · {folder}"));
    poll(&app, &mut state);
    assert_eq!(state.workspace.place.session, "another");
    app.current_model.clear();
    state.workspace.place.folder = "~/one/two/three/four/five/six".to_string();
    assert_eq!(tab_title(&app, &state), "⚠ …two/three/four/five/six");
}
