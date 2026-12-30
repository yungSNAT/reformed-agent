"""Run once on a clean, logged-in macOS desktop. Only synthetic fixtures are used."""

import argparse
import collections
import hashlib
import json
import os
import platform
import signal
import sqlite3
import subprocess  # nosec B404 - Native tests require direct process control
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

from package import (
    EXECUTABLES,
    STABLE,
    assess,
    digest,
    install,
    plan,
    require,
    verify_dmg,
    version,
)

START = time.monotonic()


def record(event, **values):
    print(
        json.dumps(dict(event=event, elapsed=round(time.monotonic() - START, 3), **values)),
        flush=True,
    )


def parse():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=("fresh", "upgrade", "preview-migration"), required=True)
    parser.add_argument("--arch", choices=("arm64", "x86_64"), required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--prior", type=Path)
    return parser.parse_args()


def setup(args):
    require(sys.platform == "darwin" and platform.machine() == args.arch, "Wrong platform")
    require(os.getuid() != 0, "Use a disposable non-root account")
    result = subprocess.run(  # nosec B603 - System architecture check
        ["/usr/sbin/sysctl", "-in", "sysctl.proc_translated"],
        capture_output=True,
        text=True,
        timeout=3,
        check=True,
    )
    require(result.stdout.strip() != "1", "Rosetta cannot qualify native installers")
    runner = Path(os.environ["RUNNER_TEMP"]).resolve(strict=True)
    home = Path(tempfile.mkdtemp(dir=runner, prefix="ra-check-"))
    require(home.parent == runner and home.stat().st_mode & 0o777 == 0o700, "Unsafe profile")
    for dirname in ("Applications", "Library", "tmp"):
        (home / dirname).mkdir()
    env = {
        "HOME": str(home),
        "TMPDIR": str(home / "tmp") + "/",
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
        "LANG": "en_US.UTF-8",
        "NO_PROXY": "localhost,127.0.0.1",
        "HERMES_HOME": str(home / "demo"),
        "REFORMED_AGENT_HOME": str(home / "demo"),
        "CFFIXED_USER_HOME": str(home),
    }
    return home, env


def rows(home):
    db = home / "demo/sessions.db"
    if not db.exists():
        return []
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=2)) as con:
        return con.execute("SELECT id,session_id,role,content FROM messages ORDER BY id").fetchall()


def receipt(home, key, reply=None):
    history = rows(home)
    users = [(i, s) for i, s, r, t in history if r == "user" and t == key]
    require(len(users) == 1, f"Expected exactly one user row for {key}")
    first, session = users[0]
    if reply:
        answers = [(i, s) for i, s, r, t in history if r == "assistant" and t == reply]
        require(
            len(answers) == 1 and answers[0][0] > first and answers[0][1] == session,
            f"Missing, duplicate or misplaced reply to {key}",
        )
    return session


def events(home, kind):
    path = home / (kind + ".jsonl")
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def cases(home, kind="requests"):
    return [event["case"] for event in events(home, kind)]


def turn(ui, home, key, *, draft=False, legacy=False):
    from driver import send, wait

    if draft:
        require(ui.editor().text("AXValue") == key, "Interrupted draft changed")
        wait("enabled Send", lambda: ui.button("Send")).press()
    else:
        send(ui, key)
    answer = "Checked " + key
    visible = ("Assistant: " if legacy else "") + answer
    wait("visible reply " + key, lambda: ui.text(visible))
    require(cases(home).count(key) == 1, f"Wrong request count for {key}")
    session = receipt(home, key, answer)
    record("chat", case=key, requests=1)
    return session


def approvals(ui, home):
    from driver import send, wait

    marker = home / "demo/permission-test.txt"
    marker.write_text("private test fixture")
    for key, choice, mode in (
        ("refuse107", "Refuse", 0o600),
        ("allow106", "Allow once", 0o777),
        ("repeat111", "Refuse", 0o600),
    ):
        marker.chmod(0o600)
        send(ui, key)
        wait("displayed approval command", lambda: ui.text("permission-test.txt", partial=True))
        button = wait("enabled " + choice, lambda label=choice: ui.button(label))
        require(marker.stat().st_mode & 0o777 == 0o600, "Ran before consent")
        button.press()
        wait("model tool return", lambda expected=key: expected in cases(home, "outcomes"))
        (outcome,) = [item["outcome"] for item in events(home, "outcomes") if item["case"] == key]
        reply = outcome + " " + key
        wait("approval reply", lambda text=reply: ui.text(text))
        require(cases(home).count(key) == 2 and not ui.button("Refuse"), "Unexpected tool flow")
        require(marker.stat().st_mode & 0o777 == mode, "Wrong command effect")
        receipt(home, key, reply)
        record("approval", case=key, choice=choice, mode=oct(mode), requests=2)
    marker.chmod(0o600)


def verify_interruption(ui, home, key):
    from driver import wait

    wait("delayed provider finished", lambda: key in cases(home, "delays"), 40)
    time.sleep(1)
    require(cases(home).count(key) == 1, "Request replayed")
    require(not ui.text("Checked " + key, partial=True), "Late visible reply")
    require(
        not any(r == "assistant" and t and "Checked " + key in t for _, _, r, t in rows(home)),
        "Late persisted reply",
    )
    return receipt(home, key)


def cancel(ui, home, queued):
    from driver import send, wait

    key = "cancel104"
    send(ui, key)
    wait("partial reply", lambda: ui.text("Working " + key, partial=True))
    if queued:
        send(ui, "collision110")
        wait("queued message", lambda: ui.text("Waiting for its turn"))
    require(key not in cases(home, "delays"), "Provider already finished")
    started = time.monotonic()
    wait("Stop", lambda: ui.button("Stop")).press()
    wait("partial marked stopped", lambda: ui.text("Stopped"))
    if queued:
        wait("unsent message", lambda: ui.text("Not sent"))
    elapsed = time.monotonic() - started
    require(key not in cases(home, "delays"), "Stop did not interrupt the reply")
    session = turn(ui, home, "health108")
    require(verify_interruption(ui, home, key) == session, "Stop lost the active session")
    require("collision110" not in cases(home), "Stop let the queued message run")
    require(
        not any(t == "collision110" for _, _, _, t in rows(home)), "Unsent draft stored as sent"
    )
    record("stop", seconds=round(elapsed, 3), queued=queued)


def reconnect(ui, app, home):
    from driver import send, type_message, wait

    key = "reconnect105"
    send(ui, key)
    wait("partial reply before loss", lambda: ui.text("Working " + key, partial=True))
    require(key not in cases(home, "delays"), "Provider already finished")
    started = time.monotonic()
    old = app.interrupt_child()
    new = wait("new gateway", lambda: (pid := app.child()) and pid != old and pid, 35)
    wait("Connected after gateway loss", lambda: ui.text("Connected"))
    wait("interrupted warning", lambda: ui.text("previous reply was interrupted", partial=True))
    elapsed = time.monotonic() - started
    type_message(ui, "restart109")
    require("restart109" not in cases(home), "Unsubmitted draft sent")
    wait(
        "recovery dismissal",
        lambda: ui.button("Dismiss previous reply notice", identifier="recovery-dismiss-btn"),
    ).press()
    session = turn(ui, home, "restart109", draft=True)
    require(verify_interruption(ui, home, key) == session, "Reconnect lost the active session")
    record("reconnect", previous=old, current=new, seconds=round(elapsed, 3))


def baseline_run(args, prior, env, home):
    from driver import desktop

    binaries = install(home, env, args.arch, args.prior.absolute(), *prior, record)
    with desktop(binaries, env, record, legacy=args.case == "upgrade") as (ui, _):
        turn(ui, home, "upgrade101", legacy=args.case == "upgrade")
    saved = rows(home)
    require(saved and cases(home) == ["upgrade101"], "Invalid migration baseline")
    record("seeded", rows=len(saved), sha256=hashlib.sha256(json.dumps(saved).encode()).hexdigest())
    return saved


def resume(ui, home, saved):
    from driver import wait

    previous = "Checked upgrade101"
    item = wait("previous chat", lambda: ui.text(previous) or ui.button("upgrade101", partial=True))
    if item.text("AXRole") == "AXButton":
        item.press()
    wait("previous reply", lambda: ui.text(previous))
    require(rows(home) == saved, "Opening previous chat changed messages")
    original = receipt(home, "upgrade101", previous)
    require(turn(ui, home, "return102") == original, "Follow-up went to a new session")
    record("resumed", saved_rows=len(saved))


def rename_check(binaries, home, env):
    profile = home / "rename"
    sessions = profile / "sessions"
    sessions.mkdir(parents=True)
    isolated = dict(env, HERMES_HOME=str(profile), REFORMED_AGENT_HOME=str(profile))
    for item in ("first", "notes"):
        (sessions / (item + ".json")).write_text(
            json.dumps(
                {
                    "session_info": {"session_id": item},
                    "messages": [{"role": "user", "content": "unique " + item}],
                }
            )
        )
    first, notes = sessions / "first.json", sessions / "notes.json"
    old = (digest(first), digest(notes))
    for name in ("notes", "clear"):
        result = subprocess.run(  # nosec B603 - Installed CLI, synthetic chat names
            [binaries / "reformed", "sessions", "rename", "--id", "first", "--name", name],
            env=isolated,
            cwd=home,
            capture_output=True,
            timeout=18,
            check=False,
        )
        if name == "notes":
            require(
                result.returncode > 0 and (digest(first), digest(notes)) == old,
                "Collision lost a chat",
            )
        else:
            result.check_returncode()
            require(
                not first.exists() and (digest(sessions / "clear.json"), digest(notes)) == old,
                "Ordinary rename changed contents",
            )
    record("rename", collision_refused=True, ordinary_rename=True)


@contextmanager
def provider(home, env):
    from driver import wait

    fixture = Path(__file__).resolve().parents[1] / "fixture.py"
    service = subprocess.Popen(  # nosec B603 - Isolated Python runs the local fixture
        ["/usr/bin/python3", "-I", "-B", fixture, home, "24"],
        env=env,
        cwd=home,
    )
    try:
        wait("loopback fixture", lambda: (home / "ready").is_file(), 8)
        yield
        require(service.poll() is None, "Fixture stopped early")
    finally:
        if service.poll() is None:
            service.terminate()
        service.wait(timeout=6)


def verify_history(home, config, settings, saved, prior):
    require(digest(config) == settings and rows(home)[: len(saved)] == saved, "Stored data changed")
    db = (home / "demo/sessions.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(db, uri=True)) as con:
        require(con.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "Damaged database")
    expected = (["upgrade101", "return102"] if prior else ["fresh103"]) + [
        "refuse107",
        "refuse107",
        "allow106",
        "allow106",
        "repeat111",
        "repeat111",
        "cancel104",
        "health108",
        "reconnect105",
        "restart109",
    ]
    require(cases(home) == expected, "Unexpected, reordered or repeated request")
    record("persisted", config_sha256=settings, requests=collections.Counter(expected))


def exercise(args, home, env, prior):
    from driver import desktop

    config = home / "demo/config.yaml"
    settings = digest(config)
    saved = baseline_run(args, prior, env, home) if prior else []
    current = install(
        home, env, args.arch, args.candidate.absolute(), args.version, args.sha256, record
    )
    try:
        require(rows(home) == saved and digest(config) == settings, "Install changed user data")
        with desktop(current, env, record) as (ui, app):
            if saved:
                resume(ui, home, saved)
            else:
                turn(ui, home, "fresh103")
            approvals(ui, home)
            cancel(ui, home, version(args.version) > version(STABLE[0]))
            reconnect(ui, app, home)
        verify_history(home, config, settings, saved, prior)
        for name in EXECUTABLES:
            reported = subprocess.run(  # nosec B603 - Verified binary, fixed option
                [current / name, "--version"],
                env=env,
                cwd=home,
                timeout=12,
                capture_output=True,
                text=True,
                check=True,
            ).stdout
            require(args.version in reported.split(), "Unexpected binary version")
        rename_check(current, home, env)
    finally:
        assess(current, env, record)


def main():
    args = parse()
    prior = plan(args)
    os.umask(0o077)
    home, env = setup(args)

    def deadline(*_):
        raise TimeoutError("Mac test exceeded its deadline")

    signal.signal(signal.SIGALRM, deadline)
    signal.alarm(720)
    record(
        "start", case=args.case, arch=args.arch, version=args.version, macOS=platform.mac_ver()[0]
    )
    verify_dmg(args.candidate, args.sha256)
    if prior:
        verify_dmg(args.prior, prior[1])
    with provider(home, env):
        exercise(args, home, env, prior)
    record("functional-pass", case=args.case, dmg_sha256=args.sha256)
    signal.alarm(0)


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        record("failed", reason=str(exc))
        raise
