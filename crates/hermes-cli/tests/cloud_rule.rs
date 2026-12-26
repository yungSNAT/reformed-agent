// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`, at the command line and in scheduled jobs.
//! The provider `mock` stands in for the cloud: the rule refuses it as an unknown name, and with
//! the rule off its calls reach a scripted server on this computer and nothing else.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::fmt::Debug;
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::{body_string_contains, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use support::isolated_hermes;

const NEVER: &str = "safety: {cloud_escalation: never}\n";
const CHEAP: &str = "smart_model_routing:
  enabled: true
  cheap_model: {provider: mock, model: cheap}
";
const JOB: &str = "fixture-job";

/// A home whose settings name a cloud provider and a local one, each a scripted server.
struct Profile {
    sandbox: tempfile::TempDir,
    cloud: MockServer,
    local: MockServer,
}

impl Profile {
    async fn new(model: &str, extra: &str) -> Self {
        let reply = json!({
            "model": "fixture",
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
        });
        let (cloud, local) = (MockServer::start().await, MockServer::start().await);
        for server in [&cloud, &local] {
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_json(&reply))
                .mount(server)
                .await;
        }
        let sandbox = tempfile::tempdir().unwrap();
        let home = sandbox.path().join("hermes");
        std::fs::create_dir_all(home.join("cron")).unwrap();
        let settings = format!(
            "model: '{model}'
streaming: {{enabled: false}}
agent: {{background_review_enabled: false}}
llm_providers:
  mock: {{base_url: '{}', api_key: made-up, discover_models: false}}
  ollama: {{base_url: '{}', discover_models: false}}
  nous-api: {{base_url: '{}', api_key: made-up, discover_models: false}}
{extra}",
            cloud.uri(),
            local.uri(),
            local.uri(),
        );
        std::fs::write(home.join("config.yaml"), settings).unwrap();
        Self {
            sandbox,
            cloud,
            local,
        }
    }

    /// Saves a job that `reformed cron run` can start, with a model of its own if one is given.
    fn save_job(&self, model: Option<&str>) {
        let owner = hermes_cron::CronJobOwner::local_cli(vec!["read_file".to_string()]);
        let mut job = hermes_cron::CronJob::new("0 * * * *", "Count the herons").with_owner(owner);
        job.id = JOB.to_string();
        let mut job = serde_json::to_value(&job).unwrap();
        if let Some(model) = model {
            job["model"] = json!({"model": model});
        }
        let path = format!("hermes/cron/{JOB}.json");
        std::fs::write(self.sandbox.path().join(path), job.to_string()).unwrap();
    }

    /// Runs the command and answers what it printed. No real service can be reached.
    async fn run(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let mut command = isolated_hermes(self.sandbox.path());
        command
            .env("HTTPS_PROXY", "http://127.0.0.1:0")
            .envs(env.iter().copied())
            .args(args);
        let output = tokio::time::timeout(Duration::from_secs(60), command.output())
            .await
            .expect("the command timed out")
            .unwrap();
        String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned()
    }

    /// The models asked for in the cloud, then on this computer.
    async fn asked(&self) -> [Vec<String>; 2] {
        [models(&self.cloud).await, models(&self.local).await]
    }
}

/// Every case that went wrong, reported together when the test ends.
#[derive(Default)]
struct Failures(Vec<String>);

impl Failures {
    fn check<A: PartialEq<B> + Debug, B: Debug>(
        &mut self,
        got: A,
        want: B,
        case: impl Fn() -> String,
    ) {
        if got != want {
            self.0
                .push(format!("got {got:?}, want {want:?}: {}", case()));
        }
    }
}

impl Drop for Failures {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(self.0.is_empty(), "{}", self.0.join("\n----\n"));
        }
    }
}

async fn models(server: &MockServer) -> Vec<String> {
    let mut models: Vec<String> = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .filter_map(|body| body["model"].as_str().map(str::to_owned))
        .collect();
    models.dedup();
    models
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_line_sends_nothing_to_a_cloud_provider() {
    let mut failures = Failures::default();
    let chat = &["chat", "--query", "hi"][..];
    let other = &["--model", "mock:other", "chat", "--query", "hi"][..];
    // `chat` takes no fallback when it starts; a scheduled job does.
    for (name, model, extra, args, without, with) in [
        ("main", "mock:main", "", chat, "main", ""),
        (
            "one-shot",
            "mock:main",
            "",
            &["--oneshot", "hi"],
            "main",
            "",
        ),
        ("model flag", "ollama:local", "", other, "other", ""),
        (
            "fallback",
            "absent:main",
            "fallback_model: 'mock:backup'\n",
            chat,
            "",
            "",
        ),
        (
            "cheap",
            "ollama:llama3.1:8b",
            CHEAP,
            chat,
            "cheap",
            "llama3.1:8b",
        ),
    ] {
        let open = Profile::new(model, extra).await;
        let text = open.run(args, &[]).await;
        failures.check(
            open.asked().await,
            [without.split_whitespace().collect::<Vec<_>>(), vec![]],
            || format!("{name}, no rule: {text}"),
        );

        let closed = Profile::new(model, &format!("{extra}{NEVER}")).await;
        let text = closed.run(args, &[]).await;
        let local: Vec<&str> = with.split_whitespace().collect();
        failures.check(closed.asked().await, [vec![], local], || {
            format!("{name}, never: {text}")
        });
        let told = !with.is_empty() || text.contains("cloud_escalation");
        failures.check(told, true, || format!("{name}, message: {text}"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_that_cannot_be_read_refuses_and_the_environment_stays_a_limit() {
    let mut failures = Failures::default();
    let never = &[("HERMES_CLOUD_ESCALATION", "never")][..];
    for (rule, env, sent) in [
        ("safety: {cloud_escalation: allow}\n", &[][..], true),
        ("safety: {other: 1}\n", &[], true),
        ("safety: {cloud_escalation: allow}\n", never, false),
        ("safety: {cloud_escalation: ' ASK '}\n", &[], false),
        ("safety: {cloud_escalation: sometimes}\n", &[], false),
        ("safety: {cloud_escalation: 7}\n", &[], false),
        ("safety: 7\n", &[], false),
    ] {
        let profile = Profile::new("mock:main", rule).await;
        let text = profile.run(&["chat", "--query", "hi"], env).await;
        let cloud = if sent { vec!["main"] } else { vec![] };
        failures.check(profile.asked().await, [cloud, vec![]], || {
            format!("{rule}, {env:?}: {text}")
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_job_sends_nothing_to_a_cloud_provider() {
    let mut failures = Failures::default();
    for (name, model, extra, job, without, with) in [
        ("main", "mock:main", "", None, ["gpt-5.5", ""], ["", ""]),
        (
            "per job",
            "mock:main",
            "",
            Some("mock:job"),
            ["job", ""],
            ["", ""],
        ),
        // A job's model goes to the provider of the main model, whatever provider it names.
        (
            "per job, local main",
            "ollama:local",
            "",
            Some("mock:job"),
            ["", "job"],
            ["", "job"],
        ),
        (
            "fallback",
            "absent:main",
            "fallback_model: 'mock:backup'\n",
            None,
            ["gpt-5.5", ""],
            ["", ""],
        ),
        (
            "next fallback",
            "absent:main",
            "fallback_models: ['mock:a', 'ollama:b']\n",
            None,
            ["gpt-5.5", ""],
            ["", "gpt-5.5"],
        ),
        (
            "no other model",
            "mock:main",
            "fallback_model: 'ollama:b'\n",
            None,
            ["gpt-5.5", ""],
            ["", ""],
        ),
        // A job takes no cheap route.
        (
            "cheap",
            "ollama:local",
            CHEAP,
            None,
            ["", "gpt-5.5"],
            ["", "gpt-5.5"],
        ),
    ] {
        for (rule, expected) in [("", without), (NEVER, with)] {
            let profile = Profile::new(model, &format!("{extra}{rule}")).await;
            profile.save_job(job);
            let text = profile.run(&["cron", "run", JOB], &[]).await;
            let expected = expected.map(|models| models.split_whitespace().collect::<Vec<_>>());
            failures.check(profile.asked().await, expected, || {
                format!("{name}, {rule:?}: {text}")
            });
        }
    }
}

/// The agent loop builds a provider of its own when the model refuses the tools. A job's loop
/// knows no `llm_providers`, so the address comes from the environment. `127.1` is this computer,
/// written so that the rule does not take it for a local address.
#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_job_retries_no_refused_tools_in_the_cloud() {
    for (rule, retried) in [("", true), (NEVER, false)] {
        let profile = Profile::new("nous-api:openai/fixture", rule).await;
        Mock::given(method("POST"))
            .and(body_string_contains("read_file"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error": {"message": "Invalid input: expected \"function\""}
            })))
            .with_priority(1)
            .mount(&profile.local)
            .await;
        profile.save_job(Some("nous-api:openai/fixture"));
        let cloud = format!("http://127.1:{}", profile.cloud.address().port());
        let env = [("NOUS_API_KEY", "made-up"), ("NOUS_BASE_URL", &cloud)];
        let text = profile.run(&["cron", "run", JOB], &env).await;
        let [cloud, local] = profile.asked().await;
        assert_eq!(
            !cloud.is_empty(),
            retried,
            "{rule:?}: {cloud:?} {local:?} {text}"
        );
        assert_eq!(local, ["openai/fixture"], "{rule:?}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_other_settings_file_lifts_the_rule_and_a_broken_one_refuses() {
    let mut failures = Failures::default();
    let closed = format!("{NEVER}model: 'mock:main'\n");
    for (name, rule, overlay, sent) in [
        (
            "allow over never",
            NEVER,
            "safety: {cloud_escalation: allow}\n",
            false,
        ),
        ("never over nothing", "", closed.as_str(), false),
        ("broken overlay", "", "safety: [unclosed\n", false),
        ("no rule", "", "max_turns: 9\n", true),
    ] {
        let profile = Profile::new("mock:main", rule).await;
        let home = profile.sandbox.path().join("hermes");
        std::fs::write(home.join("cli-config.yaml"), overlay).unwrap();
        let text = profile.run(&["chat", "--query", "hi"], &[]).await;
        let cloud = if sent { vec!["main"] } else { vec![] };
        failures.check(profile.asked().await, [cloud, vec![]], || {
            format!("{name}: {text}")
        });
    }

    // Nothing of a broken `config.yaml` is used, so the model and its address come from elsewhere.
    let profile = Profile::new("mock:main", "").await;
    let home = profile.sandbox.path().join("hermes");
    std::fs::rename(home.join("config.yaml"), home.join("cli-config.yaml")).unwrap();
    std::fs::write(home.join("config.yaml"), "safety: [unclosed\n").unwrap();
    let text = profile.run(&["chat", "--query", "hi"], &[]).await;
    let none: [Vec<String>; 2] = Default::default();
    failures.check(profile.asked().await, none, || {
        format!("broken config: {text}")
    });
    let told = text.contains("Cloud escalation blocked") && text.contains("config.yaml");
    failures.check(told, true, || format!("broken config, message: {text}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn kanban_specify_refuses_a_cloud_endpoint() {
    // The board is empty, so nothing is sent with or without the rule.
    let extra = "auxiliary: {triage_specifier: {model: m, base_url: 'https://cloud.invalid/v1'}}\n";
    for (rule, expected) in [
        ("", "No matching triage tasks"),
        (NEVER, "cloud_escalation"),
    ] {
        let profile = Profile::new("ollama:local", &format!("{extra}{rule}")).await;
        let text = profile.run(&["kanban", "specify", "--all"], &[]).await;
        assert!(text.contains(expected), "{rule:?}: {text}");
    }
}
