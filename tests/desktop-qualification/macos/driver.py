"""Launch with the OS and an isolated profile, then control only the identified app."""

import ctypes as c
import os
import signal
import subprocess  # nosec B404 - Native tests require direct process control
import time
from contextlib import contextmanager
from pathlib import Path

from native_ax import Window, bind
from package import require

pidpath = bind(
    c.CDLL("/usr/lib/libproc.dylib"), "proc_pidpath", c.c_int, c.c_int, c.c_void_p, c.c_uint32
)


def wait(description, query, seconds=20):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = query()
        if value:
            return value
        time.sleep(0.15)
    raise RuntimeError(f"Timed out waiting for {description}")


def executable(pid):
    buf = c.create_string_buffer(4096)
    return Path(os.fsdecode(buf.value)) if pidpath(pid, buf, len(buf)) > 0 else None


def identify(path, parent=None):
    # Never collect arguments or environment variables.
    output = subprocess.run(  # nosec B603 - Fixed system process list
        ["/bin/ps", "-U", str(os.getuid()), "-o", "pid=,ppid=,ucomm="],
        capture_output=True,
        text=True,
        timeout=4,
        check=True,
    )
    matches = []
    for line in output.stdout.splitlines():
        fields = line.split(None, 2)
        if len(fields) < 3 or not fields[2].lower().startswith("reformed"):
            continue
        pid, ppid = map(int, fields[:2])
        if (parent is None or parent == ppid) and executable(pid) == path:
            matches.append(pid)
    require(len(matches) <= 1, "Ambiguous process identity")
    return matches[0] if matches else None


class Application:
    def __init__(self, binaries, env):
        self.path = binaries / "reformed-desktop"
        self.engine = binaries / "reformed"
        require(not identify(self.path), "Unexpected existing app")
        args = []
        for key, value in env.items():
            args.extend(["--env", f"{key}={value}"])
        subprocess.run(  # nosec B603 - System launcher, installed bundle
            ["/usr/bin/open", "-n", *args, binaries.parents[1]],
            env=env,
            check=True,
            timeout=40,
        )
        self.pid = wait("installed desktop process", lambda: identify(self.path))

    def poll(self):
        return None if executable(self.pid) == self.path else "or changed path"

    def child(self):
        require(self.poll() is None, "Desktop exited unexpectedly")
        return identify(self.engine, self.pid)

    def interrupt_child(self):
        pid = self.child()
        require(pid and pid == self.child(), "Expected one private bundled gateway")
        os.kill(pid, signal.SIGKILL)
        return pid


@contextmanager
def desktop(binaries, env, record, legacy=False):
    app = Application(binaries, env)
    try:
        record("launch-services", pid=app.pid, legacy=legacy)
        ui = Window(app)
        wait("application window", ui.window)
        wait("message editor", ui.editor)
        if not legacy:
            wait("connected", lambda: ui.text("Connected"))
            choice = ui.button("Stop with the window")
            if choice:
                choice.press()
                wait("private gateway choice", lambda: not ui.button("Stop with the window"))
        wait("bundled gateway", app.child)
        record("window", legacy=legacy, pid=app.pid, gateway=app.child())
        yield ui, app
        child = app.child()
        ui.close()
        wait("closed desktop", app.poll)
        if child:
            wait("closed private gateway", lambda: executable(child) != app.engine)
        record("closed")
    finally:
        if app.poll() is None:
            os.kill(app.pid, signal.SIGTERM)


def type_message(ui, key):
    wait("editor", ui.editor)
    ui.type(key)
    wait("exact draft", lambda: (item := ui.editor()) and item.text("AXValue") == key)


def send(ui, key):
    type_message(ui, key)
    wait("enabled Send", lambda: ui.button("Send")).press()
