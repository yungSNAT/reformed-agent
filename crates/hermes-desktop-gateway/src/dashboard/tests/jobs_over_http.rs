// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use hermes_cron::JobStatus;

use super::jobs::{assert_says, assert_silent, job, text};
use super::*;

fn save(served: &Served, file: &str, contents: impl AsRef<[u8]>) {
    let folder = served.home.path().join("cron");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(file), contents).unwrap();
}

/// `/jobs` as a signed-in browser gets it. Whatever its state, it has the sign-out form and the
/// policy that lets the form send its origin.
async fn jobs_page(served: &Served) -> Reply {
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/jobs", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    page.assert_strict();
    assert_eq!(page.header("content-type").as_deref(), Some(HTML));
    assert!(page.body.contains("action=\"/logout\""));
    assert_says(
        &text(&page.body),
        "This page is read-only. Reload it to update.",
    );
    page
}

#[tokio::test]
async fn a_home_without_jobs_says_how_to_create_one() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let empty =
        "No scheduled jobs yet. Create one with reformed cron create --schedule \"0 9 * * *\" \
                 --prompt \"Say hello\". The schedule is in UTC.";
    let page = text(&jobs_page(&served).await.body);
    assert_says(&page, empty);
    assert_says(
        &page,
        "Scheduled jobs The gateway is not running. Jobs run only whilst the gateway, a terminal \
         chat or an editor session (reformed acp) is open. Start the gateway with reformed gateway \
         run.",
    );
    assert_silent(&page, "Warning:");
    assert!(!served.home.path().join("cron").exists());

    std::fs::create_dir(served.home.path().join("cron")).unwrap();
    assert_says(&text(&jobs_page(&served).await.body), empty);

    let saved = serde_json::to_string(&job("a", JobStatus::Failed, -60)).unwrap();
    save(&served, "a.json", saved);
    save(&served, "b.json", "{");
    let page = text(&jobs_page(&served).await.body);
    assert_silent(&page, empty);
    assert_says(&page, "Cannot be read: b.json.");
    assert_says(&page, "Job a State Stopped");
    let home = served.home.path();
    assert_says(&page, &format!("jobs are in {}. If", home.display()));
    let folder = home.join("cron");
    assert_says(&page, &format!("move it out of {},", folder.display()));

    std::fs::remove_dir_all(served.home.path().join("cron")).unwrap();
    std::fs::write(served.home.path().join("cron"), "a file").unwrap();
    let page = text(&jobs_page(&served).await.body);
    assert_says(
        &page,
        "Warning: the scheduled jobs could not be read. Check that this user can open the home \
         folder.",
    );
    assert_silent(&page, empty);
    served.stop().await;
}

#[tokio::test]
async fn the_jobs_page_says_whether_the_gateway_runs() {
    let probes: [(GatewayProbe, &str); 2] = [
        (running, "The gateway is running (PID 4242)."),
        (
            |_| Err(std::io::Error::other("fixture probe failed")),
            "The gateway could not be checked. Run reformed doctor --deep.",
        ),
    ];
    for (probe, sentence) in probes {
        let served = Served::start(PLAIN_CONFIG, probe).await;
        let page = text(&jobs_page(&served).await.body);
        assert_says(&page, sentence);
        assert_silent(&page, "not running");
        assert_silent(&page, "fixture probe failed");
        served.stop().await;
    }
}

#[tokio::test]
async fn the_jobs_page_needs_a_session_and_can_end_it() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let saved = serde_json::to_string(&job("a", JobStatus::Active, 5)).unwrap();
    save(&served, "a.json", saved);
    let cookie = served.sign_in().await;
    let headers = [("Cookie", cookie.as_str())];
    let page = served.call("GET", "/jobs", &headers).await;
    assert_says(&page.body, "<h3>Job a</h3>");
    let out = served.post("/logout", &headers).await;
    assert_eq!(out.status, 303);
    for headers in [&headers[..], &[]] {
        let refused = served.call("GET", "/jobs", headers).await;
        assert_eq!(refused.status, 401);
        refused.assert_strict();
        assert_says(&refused.body, "<h1>Sign in again</h1>");
        assert_silent(&refused.body, "Job a");
        assert_silent(&refused.body, "Sign out");
    }
    served.stop().await;
}

#[tokio::test]
async fn each_page_marks_only_itself_as_current() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let cookie = served.sign_in().await;
    for (path, label) in PAGES {
        let page = served
            .call("GET", path, &[("Cookie", cookie.as_str())])
            .await;
        assert_eq!(page.body.matches("aria-current=\"page\"").count(), 1);
        for (other, name) in PAGES {
            let current = if other == path {
                " aria-current=\"page\""
            } else {
                ""
            };
            let other = other.replace('/', "&#x2f;");
            assert_says(
                &page.body,
                &format!("<a href=\"{other}\"{current}>{name}</a>"),
            );
        }
        assert_says(&page.body, &format!("<h1>{label}</h1>"));
    }
    served.stop().await;
}

/// Every file and folder under `dir`, with its size, time and permissions.
fn snapshot(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = path.metadata().unwrap();
        let (size, time, access) = (meta.len(), meta.modified().unwrap(), meta.permissions());
        found.push(format!("{path:?} {size} {time:?} {access:?}"));
        if meta.is_dir() {
            found.extend(snapshot(&path));
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn the_jobs_page_changes_nothing_in_the_home_folder() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let home = served.home.path();
    let before = snapshot(home);
    jobs_page(&served).await;
    assert_eq!(snapshot(home), before);

    let saved = serde_json::to_string(&job("a", JobStatus::Failed, -60)).unwrap();
    save(&served, "a.json", saved);
    save(&served, "b.json", "{");
    let before = snapshot(home);
    assert_eq!(before.len(), 4, "{before:?}");
    let page = jobs_page(&served).await;
    assert_eq!(snapshot(home), before);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let cron = home.join("cron");
        let set = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(&cron, 0o500);
        set(home, 0o500);
        let read_only = snapshot(home);
        let again = jobs_page(&served).await;
        assert_eq!(snapshot(home), read_only);
        assert_eq!(text(&again.body), text(&page.body));
        set(home, 0o700);
        set(&cron, 0o700);
    }
    assert_says(&text(&page.body), "Job a");
    served.stop().await;
}
