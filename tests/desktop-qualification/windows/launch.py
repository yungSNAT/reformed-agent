"""Private one-off MSI qualification. Only a trusted disposable hosted Windows worker."""

import ctypes as c
import hashlib
import json
import os
import re
import sqlite3
import subprocess as sp  # nosec B404 - Native tests require direct process control
import sys
import tempfile
import time
import winreg
from contextlib import closing
from ctypes.wintypes import DWORD, HANDLE
from pathlib import Path

HERE = Path(__file__).resolve().parent
BIN = Path(r"C:\Program Files\Reformed Agent Desktop")
APP = BIN / "reformed-desktop.exe"
ENGINE = BIN / "reformed.exe"
SERVICE = HERE.parent / "fixture.py"
CASES = {
    "chat": {},
    "approval": {"refuse107": 2, "allow106": 2, "repeat111": 2},
    "cancel": {"cancel104": 1, "health108": 1},
    "reconnect": {"reconnect105": 1, "health108": 1},
}


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def fixture(root):
    # The only command put to the approval card appends one line inside this new, private run.
    target = (root / "tmp/mark.txt").as_posix()
    require(re.fullmatch(r"[A-Za-z]:/[A-Za-z0-9_./-]+", target), "Unsafe shell path")
    command = 'sh -c "echo marker >> ' + target + '"'
    (root / "request.txt").write_text(command, encoding="ascii")


def saved_replies(root, expected):
    with closing(
        sqlite3.connect((root / "demo/sessions.db").as_uri() + "?mode=ro", uri=True)
    ) as db:
        require(
            db.execute("pragma integrity_check").fetchall() == [("ok",)],
            "SQLite integrity",
        )
        messages = db.execute(
            "select session_id,role,content from messages where active=1 order by id"
        ).fetchall()
    users = [s for _, role, s in messages if role == "user"]
    replies = [s or "" for _, role, s in messages if role == "assistant"]
    require(users == list(expected), "Lost, replayed or unexpected user message")
    require(len({sid for sid, _, _ in messages}) == 1, "Chat identity changed")
    return replies


def verify_reply(rows, replies, key, count):
    calls = [r for r in rows if r["case"] == key]
    require(
        len(calls) == count and calls[0]["stream"],
        "Wrong request count or no stream for " + key,
    )
    if count == 2:
        require(
            "terminal" in calls[0]["tools"] and calls[1]["roles"][-1] == "tool",
            "No tool result",
        )
        require(
            sum(s.endswith(" " + key) for s in replies) == 1,
            "Missing tool reply for " + key,
        )
    else:
        wanted = 0 if key in ("cancel104", "reconnect105") else 1
        require(
            sum(("Checked " + key) in s for s in replies) == wanted,
            "Unexpected final reply for " + key,
        )


def verify(root, case):
    rows = [json.loads(s) for s in (root / "requests.jsonl").read_text().splitlines()]
    expected = (
        {"upgrade101": 1, "return102": 1} if case == "upgrade" else {"fresh103": 1, **CASES[case]}
    )
    require(len(rows) == sum(expected.values()), "Unexpected provider request count")
    replies = saved_replies(root, expected)
    for key, count in expected.items():
        verify_reply(rows, replies, key, count)
    if case == "approval":
        require(
            (root / "tmp/mark.txt").read_text().splitlines() == ["marker"],
            "Allow once effect",
        )
    print(
        "PASS",
        case,
        "SQLite integrity, single chat, submissions and replies",
        expected,
        flush=True,
    )


OLD = "0.25.11"
V1 = "1.0.0"
OLD_SHA = "C7FB3852E5F480350FC3DB92264DF3B7F6E024C554F7E1B230B95FB250009313"
NAME = "reformed-desktop-windows-x86_64.msi"
WEBVIEW = r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest().upper()


def registered():
    products = []
    with winreg.OpenKey(
        winreg.HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
    ) as root:
        for i in range(winreg.QueryInfoKey(root)[0]):
            with winreg.OpenKey(root, winreg.EnumKey(root, i)) as key:
                try:
                    name = winreg.QueryValueEx(key, "DisplayName")[0]
                except FileNotFoundError:
                    continue
                if name == "Reformed Agent Desktop":
                    products.append(winreg.QueryValueEx(key, "DisplayVersion")[0])
    return products


TRUSTED = {
    "GITHUB_ACTIONS": "true",
    "REHEARSAL_RUNNER": "github-hosted",
    "GITHUB_EVENT_NAME": "workflow_dispatch",
    "RUNNER_OS": "Windows",
    "GITHUB_REPOSITORY": "yungSNAT/reformed-agent",
    "GITHUB_REF": "refs/heads/main",
}


def trusted():
    for key, value in TRUSTED.items():
        require(os.environ.get(key) == value, "Require a trusted hosted Windows dispatch")
    require(Path(sys.executable).is_absolute(), "Expected an absolute Python path")
    require(Path(os.environ["PROGRAMFILES"]) == BIN.parent, "Unexpected program directory")
    require(Path(os.environ["SYSTEMROOT"]) == Path(r"C:\Windows"), "Unexpected system root")


def preflight():
    trusted()
    require(not BIN.exists() and not registered(), "Expected a clean runner")
    for hive, key in [
        (winreg.HKEY_LOCAL_MACHINE, "SOFTWARE\\WOW6432Node\\" + WEBVIEW),
        (winreg.HKEY_CURRENT_USER, "Software\\" + WEBVIEW),
    ]:
        try:
            with winreg.OpenKey(hive, key) as install:
                version = winreg.QueryValueEx(install, "pv")[0]
        except FileNotFoundError:
            continue
        if re.fullmatch(r"[1-9]\d*\.\d+\.\d+\.\d+", version):
            print("WebView2", version)
            return
    raise RuntimeError("No WebView2 runtime. Leave the release check in place.")


def checked_msi(path, expected):
    require(
        path.parent.parent.name == "desktop-input" and path.parent.name in ("candidate", "old"),
        "Wrong source",
    )
    require(
        path.name == NAME and re.fullmatch("[0-9A-F]{64}", expected) and sha(path) == expected,
        "Installer name or content digest mismatch",
    )


def installed(version, root, env):
    require(registered() == [version], "Unexpected registration after installation")
    results = {}
    for binary in (APP, ENGINE):
        proc = sp.run(  # nosec B603 - Installed binaries, fixed version argument
            [binary, "--version"],
            env=env,
            cwd=root,
            capture_output=True,
            timeout=15,
            creationflags=sp.CREATE_NO_WINDOW,
            check=True,
            text=True,
        )
        require(proc.stdout.strip().split()[-1] == version, "Wrong installed version")
        results[binary.name] = sha(binary)
    if version == OLD:
        require(
            results
            == {
                "reformed.exe": "43336F0F0142B361500F231A9593CC1EEFC2FF8885FCBA274C015620347A3930",
                "reformed-desktop.exe": "BE664A04DD3718C819BDC780C028A4BFD288CC62E0C95EF574DE9456F74A07AD",
            },
            "Baseline binaries differ from the published MSI",
        )
    print("Installed", version, results)
    return results


def install(path, expected, version, root, env):
    checked_msi(path, expected)
    proc = sp.run(  # nosec B603 - System MSI installer and verified package
        [
            r"C:\Windows\System32\msiexec.exe",
            "/i",
            path,
            "/qn",
            "/norestart",
            "/L*v",
            root / ("install-" + version + ".log"),
        ],
        env=env,
        cwd=root,
        timeout=270,
        check=False,
        creationflags=sp.CREATE_NO_WINDOW,
    )
    require(proc.returncode == 0, "Non-zero MSI exit " + str(proc.returncode))
    print("MSI", version, expected, "exit", proc.returncode)
    return installed(version, root, env)


def chat_receipt(root):
    profile = root / "demo"
    with closing(sqlite3.connect((profile / "sessions.db").as_uri() + "?mode=ro", uri=True)) as db:
        require(
            db.execute("pragma integrity_check").fetchall() == [("ok",)],
            "SQLite integrity",
        )
        dialogue = "select role, content from messages where active=1 and role in ('user','assistant') order by id"
        require(
            db.execute(dialogue).fetchall()
            == [("user", "upgrade101"), ("assistant", "Checked upgrade101")],
            "Real prior conversation required",
        )
        rows = [
            db.execute("select * from sessions order by id").fetchall(),
            db.execute("select * from messages order by id").fetchall(),
        ]
    require(len(rows[0]) == 1, "Unexpected number of old sessions")
    receipt = {
        "saved rows": hashlib.sha256(json.dumps(rows, default=bytes.hex).encode()).hexdigest(),
        "config": sha(profile / "config.yaml"),
    }
    print("Preservation", receipt)
    return receipt


def rename_checks(root, env):
    folder = root / "demo/sessions"
    folder.mkdir(exist_ok=True)
    for name in ("first", "notes"):
        with (folder / (name + ".json")).open("x", encoding="utf8") as out:
            json.dump(
                {
                    "session_info": {"session_id": name},
                    "messages": [{"role": "user", "content": name}],
                },
                out,
            )

    def snapshots():
        return {path.name: sha(path) for path in folder.glob("*.json")}

    before = snapshots()
    for name, explanation in [
        ("notes", "another chat already has that name"),
        ("../overwrite", "plain file name"),
        ("clear", "Session renamed"),
    ]:
        p = sp.run(  # nosec B603 - Installed CLI, synthetic session names
            [ENGINE, "sessions", "rename", "--id", "first", "--name", name],
            env=env,
            cwd=root,
            capture_output=True,
            text=True,
            timeout=15,
            check=False,
            creationflags=sp.CREATE_NO_WINDOW,
        )
        require(explanation in p.stdout + p.stderr, "Unexpected rename diagnostic")
        if name == "clear":
            require(p.returncode == 0, "Valid rename rejected")
            before["clear.json"] = before.pop("first.json")
        else:
            require(p.returncode != 0, "Invalid rename accepted")
        require(
            snapshots() == before and not (root / "demo/overwrite.json").exists(),
            "Chat overwrite",
        )
        print("Rename", name, "exit", p.returncode, "saved bytes preserved")


def run_hosted(mode):
    require(mode in ("fresh", "upgrade"), "Expected fresh or upgrade")
    preflight()
    source = Path(os.environ["RUNNER_TEMP"]) / "desktop-input"
    candidate = source / "candidate" / NAME
    expected = os.environ["MSI_SHA256"].upper()
    checked_msi(candidate, expected)
    root = Path(tempfile.mkdtemp(dir=HERE, prefix="install-"))
    env = private_env(root)
    if mode == "upgrade":
        install(source / "old" / NAME, OLD_SHA, OLD, root, env)
        result = supervise("upgrade", [str(candidate), expected])
    else:
        install(candidate, expected, V1, root, env)
        result = supervise("chat")
    installed(V1, root, env)
    rename_checks(root, env)
    statuses = [result] + [supervise(test) for test in ("approval", "cancel", "reconnect")]
    require(not any(statuses), "At least one installed UI test failed")
    print("PASS", mode, "v" + V1, "MSI SHA256", expected)


def desktop(root, case, opts):
    args = [APP] if case == "legacy" else [APP, "--private-engine"]
    startup = sp.STARTUPINFO(dwFlags=sp.STARTF_USESHOWWINDOW, wShowWindow=4)  # SW_SHOWNOACTIVATE
    with (root / (case + "-app.log")).open("xb") as log:
        app = sp.Popen(  # nosec B603 - Installed desktop, fixed arguments
            args,
            startupinfo=startup,
            stdout=log,
            stderr=sp.STDOUT,
            **opts,
        )
    sp.run(  # nosec B603 - System PowerShell and this checkout's UI test
        [
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-File",
            HERE / "uia.ps1",
            str(app.pid),
            case,
        ],
        timeout=125,
        check=True,
        **opts,
    )
    require(app.wait(timeout=12) == 0, "Desktop did not close cleanly")


def upgrade_desktop(root, opts):
    candidate, digest = json.loads(sys.stdin.readline())
    desktop(root, "legacy", opts)
    before = chat_receipt(root)
    require(
        registered() == [OLD] and Path(candidate).parent.name == "candidate",
        "Invalid upgrade source",
    )
    install(Path(candidate), digest, V1, root, os.environ)
    require(
        before == chat_receipt(root),
        "Upgrade changed the conversation or config",
    )
    desktop(root, "migrated", opts)
    require(
        before["config"] == sha(root / "demo/config.yaml"),
        "Reopen changed model settings",
    )


def worker(case):
    require(sys.stdin.readline() == "assigned\n", "No supervisor")
    trusted()
    for key in TRUSTED:
        del os.environ[key]
    root = Path.cwd()
    require(root.parent == HERE and root.name.startswith(case + "-"), "Not a disposable run")
    fixture(root)
    opts = {"stdin": sp.DEVNULL, "creationflags": sp.CREATE_NO_WINDOW}
    with (root / "fixture.log").open("xb") as log:
        model = sp.Popen(  # nosec B603 - Isolated Python runs the local fixture
            [sys.executable, "-B", "-I", SERVICE, root, "12"],
            stdout=log,
            stderr=sp.STDOUT,
            **opts,
        )
    deadline = time.monotonic() + 12
    while not (root / "ready").exists():
        require(
            time.monotonic() < deadline and model.poll() is None,
            "Fixture did not start",
        )
        time.sleep(0.1)
    try:
        if case == "upgrade":
            upgrade_desktop(root, opts)
        else:
            desktop(root, case, opts)
        require(model.poll() is None, "Fixture exited early")
        verify(root, case)
    finally:
        model.terminate()
        model.wait(timeout=4)


def inherited_env():
    system = ("SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "PATHEXT", "PROGRAMDATA")
    programs = ("PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "COMMONPROGRAMFILES")
    machine = ("PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS", "OS", "USERNAME")
    keep = system + programs + machine
    return {name: os.environ[name] for name in keep if name in os.environ}


def private_env(root):
    env = inherited_env()
    system = Path(env["SYSTEMROOT"]) / "System32"
    git = Path(env["PROGRAMFILES"]) / "Git"
    require((git / "bin/sh.exe").is_file(), "Git shell unavailable")
    home = root / "home"
    for d in [
        home / "AppData/Roaming",
        home / "AppData/Local",
        root / "tmp",
        root / "webview",
        root / "demo",
    ]:
        d.mkdir(parents=True)
    env.update(
        PATH=os.pathsep.join(
            map(
                str,
                [
                    system,
                    system.parent,
                    system / "Wbem",
                    system / "WindowsPowerShell/v1.0",
                    git / "cmd",
                    git / "bin",
                    git / "usr/bin",
                ],
            )
        ),
        HOME=home,
        USERPROFILE=home,
        HOMEDRIVE=home.drive,
        HOMEPATH=str(home)[2:],
        APPDATA=home / "AppData/Roaming",
        LOCALAPPDATA=home / "AppData/Local",
        TMP=root / "tmp",
        TEMP=root / "tmp",
        TMPDIR=root / "tmp",
        WEBVIEW2_USER_DATA_FOLDER=root / "webview",
        HERMES_HOME=root / "demo",
        REFORMED_AGENT_HOME=root / "demo",
        NO_PROXY="localhost,127.0.0.1",
    )
    return {k: str(v) for k, v in env.items()}


# JOBOBJECT_EXTENDED_LIMIT_INFORMATION, including the six 64-bit I/O counters.
class Limits(c.Structure):
    _fields_ = [
        ("times", c.c_int64 * 2),
        ("flags", DWORD),
        ("working_set", c.c_size_t * 2),
        ("active", DWORD),
        ("affinity", c.c_size_t),
        ("priority", DWORD),
        ("scheduling", DWORD),
        ("io", c.c_uint64 * 6),
        ("memory", c.c_size_t * 4),
    ]


def worker_result(root, case, proc):
    for line in (root / "test.log").read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith(
            (
                "PASS ",
                "Preservation ",
                "Installed ",
                "MSI ",
                "RuntimeError:",
                "Timed out during ",
            )
        ) or re.match(r"^20\d\d-", line):
            print(line[:330])
        elif "Managed policy denied submission" in line:
            print("Managed policy denied submission. No exception or ACL changes attempted.")
    print(case, "exit", proc.returncode, flush=True)
    return proc.returncode


def supervise(case, package=None):
    trusted()
    root = Path(tempfile.mkdtemp(dir=HERE, prefix=case + "-"))
    print("Run", root.name, flush=True)
    kernel = c.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = HANDLE
    job = HANDLE(kernel.CreateJobObjectW(None, None))
    if not job:
        raise c.WinError(c.get_last_error())
    proc = None
    try:
        limits = Limits(flags=0x2000)  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        if not kernel.SetInformationJobObject(job, 9, c.byref(limits), c.sizeof(limits)):
            raise c.WinError(c.get_last_error())
        with (root / "test.log").open("xb") as output:
            proc = sp.Popen(  # nosec B603 - Isolated Python runs this test worker
                [sys.executable, "-B", "-I", "-u", Path(__file__).resolve(), "--worker", case],
                cwd=root,
                env=private_env(root) | TRUSTED,
                stdin=sp.PIPE,
                stdout=output,
                stderr=sp.STDOUT,
                creationflags=sp.CREATE_NO_WINDOW,
            )
            if not kernel.AssignProcessToJobObject(job, HANDLE(int(proc._handle))):
                raise c.WinError(c.get_last_error())
            command = b"assigned\n" + json.dumps(package).encode("ascii") + b"\n"
            proc.communicate(input=command, timeout=650 if package else 160)
    finally:
        kernel.CloseHandle(job)
        if proc and proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
    return worker_result(root, case, proc)


if __name__ == "__main__":
    require(
        sys.platform == "win32" and c.sizeof(c.c_void_p) == 8 and sys.version_info >= (3, 11),
        "Use Python 3.11 or newer on 64-bit Windows",
    )
    if sys.argv[1:2] == ["--worker"]:
        require(sys.argv[2] in (*CASES, "upgrade"), "Unexpected case")
        worker(sys.argv[2])
    else:
        run_hosted(sys.argv[1])
