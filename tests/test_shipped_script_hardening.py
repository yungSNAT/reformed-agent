# SPDX-License-Identifier: MIT
# See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

"""Hardening in skill and plugin scripts that ship with the repository.

Each module is loaded from its file. The host modules a plugin imports at the
top (``hermes_cli``, ``hermes_constants``, the Honcho client) are not part of
this repository, so the tests put minimal stand-ins in ``sys.modules``.

Runs with the standard library alone: ``python3 -m unittest
tests/test_shipped_script_hardening.py``.
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
import re
import shutil
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import types
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock
from urllib.error import HTTPError, URLError

ROOT = Path(__file__).resolve().parents[1]


def _stub_modules(stubs: dict[str, dict[str, object]] | None) -> dict[str, types.ModuleType]:
    modules = {}
    for name, attributes in (stubs or {}).items():
        module = types.ModuleType(name)
        for key, value in attributes.items():
            setattr(module, key, value)
        modules[name] = module
    return modules


def _load(relative: str, stubs: dict[str, dict[str, object]] | None = None) -> types.ModuleType:
    modules = _stub_modules(stubs)
    path = ROOT / relative
    spec = importlib.util.spec_from_file_location(f"hardening_{path.stem}", path)
    module = importlib.util.module_from_spec(spec)
    # Dataclasses look their module up in sys.modules while the class is built.
    modules[spec.name] = module
    with mock.patch.dict(sys.modules, modules):
        spec.loader.exec_module(module)
    return module


class PluginAuthLogTests(unittest.TestCase):
    def test_device_poll_retries_without_printing_provider_data(self) -> None:
        auth = _load("plugins/platforms/photon/auth.py", {"httpx": {}})
        auth.httpx.RequestError = ConnectionError
        auth.httpx.post = mock.Mock(side_effect=[
            ConnectionError("private detail"),
            types.SimpleNamespace(status_code=503, text="private detail"),
            types.SimpleNamespace(status_code=200, json=lambda: {"access_token": "ok"}),
        ])
        code = auth.DeviceCode("device", "user", "https://example.org", None, 30, 0)
        with self.assertLogs(auth.logger) as logs:
            self.assertEqual(auth.poll_for_token(code, interval=0), "ok")
        output = "\n".join(logs.output)
        self.assertNotIn("private detail", output)
        self.assertIn("ConnectionError", output)
        self.assertIn("503", output)

    def test_device_errors_only_display_recognised_codes(self) -> None:
        auth = _load("plugins/platforms/photon/auth.py", {"httpx": {}})
        code = auth.DeviceCode("device", "user", "https://example.org", None, 30, 0)
        for body, reason in (
            ({"error": "access_denied"}, "access_denied"),
            ({"message": "private detail"}, "HTTP 400"),
            (["private detail"], "HTTP 400"),
        ):
            with self.subTest(body=body):
                auth.httpx.post = mock.Mock(return_value=types.SimpleNamespace(
                    status_code=400, text="private detail", json=mock.Mock(return_value=body),
                ))
                with self.assertRaisesRegex(RuntimeError, reason) as raised:
                    auth.poll_for_token(code, interval=0)
                self.assertNotIn("private detail", str(raised.exception))

    def test_google_oauth_logs_omit_the_account_and_exception_message(self) -> None:
        oauth = _load("plugins/platforms/google_chat/oauth.py")
        creds = mock.Mock()
        creds.to_json.side_effect = ValueError("private detail")
        with self.assertLogs(oauth.logger, "DEBUG") as logs:
            oauth._persist_credentials(creds, Path("person@example.org.json"))
        output = "\n".join(logs.output)
        self.assertIn("ValueError", output)
        self.assertNotIn("private detail", output)
        self.assertNotIn("person@example.org", output)


class LineLogTests(unittest.IsolatedAsyncioTestCase):
    async def test_reply_fallback_keeps_status_but_not_provider_data(self) -> None:
        line = _load("plugins/platforms/line/adapter.py", {
            "gateway.platforms.base": {
                "BasePlatformAdapter": object, "MessageEvent": object,
                "MessageType": mock.Mock(), "SendResult": types.SimpleNamespace,
                "cache_image_from_bytes": mock.Mock(),
            },
            "gateway.config": {"Platform": mock.Mock()},
            "gateway.session": {"SessionSource": object},
        })
        client = mock.AsyncMock()
        client.reply.side_effect = line._LineStatusError("reply", 403)
        adapter = types.SimpleNamespace(
            _client=client, _consume_reply_token=lambda chat: ("example", True),
        )
        send = line.LineAdapter._send_text_chunks
        with self.assertLogs(line.logger, "INFO") as logs:
            result = await send(adapter, "chat", "hello", force_push=False)
        self.assertTrue(result.success)
        client.push.assert_awaited_once()
        self.assertIn("HTTP 403", "\n".join(logs.output))

        client.push.side_effect = ValueError("private detail")
        with self.assertLogs(line.logger, "ERROR") as logs:
            result = await send(adapter, "chat", "hello", force_push=True)
        self.assertFalse(result.success)
        self.assertEqual(result.error, "ValueError")
        self.assertNotIn("private detail", "\n".join(logs.output))


class DomainIntelTlsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = _load("optional-skills/research/domain-intel/scripts/domain_intel.py")

    def test_verified_context_refuses_protocols_older_than_tls_1_2(self) -> None:
        ctx = self.module.tls_context()
        self.assertEqual(ctx.minimum_version, ssl.TLSVersion.TLSv1_2)
        self.assertEqual(ctx.verify_mode, ssl.CERT_REQUIRED)
        self.assertTrue(ctx.check_hostname)

    def test_unverified_context_still_refuses_old_protocols(self) -> None:
        ctx = self.module.tls_context(verify=False)
        self.assertEqual(ctx.minimum_version, ssl.TLSVersion.TLSv1_2)
        self.assertEqual(ctx.verify_mode, ssl.CERT_NONE)
        self.assertFalse(ctx.check_hostname)

    def test_check_ssl_takes_both_contexts_from_the_helper(self) -> None:
        wrapped = mock.MagicMock()
        wrapped.__enter__.return_value.getpeercert.return_value = {}
        wrapped.__enter__.return_value.cipher.return_value = ("TLS_AES_128_GCM_SHA256", "TLSv1.3", 128)
        contexts = [mock.MagicMock(), mock.MagicMock()]
        contexts[0].wrap_socket.side_effect = ssl.SSLCertVerificationError("expired")
        contexts[1].wrap_socket.return_value = wrapped
        with mock.patch.object(self.module, "tls_context", side_effect=contexts) as helper, mock.patch.object(
            self.module.socket, "create_connection", return_value=mock.MagicMock()
        ):
            result = self.module.check_ssl("example.test")
        self.assertEqual(helper.call_args_list, [mock.call(), mock.call(verify=False)])
        self.assertIn("expired", result["verification_warning"])

    def test_check_available_takes_its_context_from_the_helper(self) -> None:
        context = mock.MagicMock()
        with (
            mock.patch.object(self.module, "tls_context", return_value=context) as helper,
            mock.patch.object(self.module.socket, "getaddrinfo", side_effect=OSError),
            mock.patch.object(self.module.socket, "create_connection", return_value=mock.MagicMock()),
            mock.patch.object(self.module.urllib.request, "urlopen", side_effect=OSError),
        ):
            result = self.module.check_available("example.invalid-tld")
        helper.assert_called_once_with(verify=False)
        context.wrap_socket.assert_called_once()
        self.assertTrue(result["signals"]["ssl_reachable"])


class OpenClawHostTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = _load("optional-skills/migration/openclaw-migration/scripts/openclaw_to_hermes.py")

    def test_host_comes_from_the_url_authority(self) -> None:
        url_host = self.module.url_host
        self.assertEqual(url_host("https://API.OpenAI.com/v1"), "api.openai.com")
        self.assertEqual(url_host("api.openai.com/v1"), "api.openai.com")
        self.assertEqual(url_host("https://openai.com.proxy.example/v1"), "openai.com.proxy.example")
        self.assertEqual(url_host("https://proxy.example/openai.com"), "proxy.example")
        self.assertEqual(url_host("http://[::1"), "")
        self.assertEqual(url_host("//api.openai.com/v1"), "api.openai.com")
        self.assertEqual(url_host("https://someone@API.openai.com:8443/v1"), "api.openai.com")

    def _provider_env_vars(self, base_url: str) -> list[str]:
        import tempfile

        added: list[str] = []
        with tempfile.TemporaryDirectory() as source, tempfile.TemporaryDirectory() as target:
            migrator = self.module.Migrator(
                source_root=Path(source),
                target_root=Path(target),
                execute=False,
                workspace_target=None,
                overwrite=False,
                migrate_secrets=True,
                output_dir=None,
            )
            migrator.merge_env_values = lambda values, *_args, **_kwargs: added.extend(values)
            migrator.migrate_provider_keys(
                {"models": {"providers": {"custom": {"apiKey": "placeholder", "baseUrl": base_url}}}}
            )
        return added

    def test_provider_key_mapping_reads_the_host(self) -> None:
        self.assertEqual(self._provider_env_vars("https://api.openai.com/v1"), ["OPENAI_API_KEY"])
        self.assertEqual(self._provider_env_vars("//api.openai.com/v1"), ["OPENAI_API_KEY"])
        self.assertEqual(self._provider_env_vars("https://openai.com.proxy.example/v1"), [])
        self.assertEqual(self._provider_env_vars("https://proxy.example/openai.com/v1"), [])


class SpotifyIdTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = _load(
            "plugins/spotify/client.py",
            {
                "httpx": {},
                "hermes_cli": {},
                "hermes_cli.auth": {"AuthError": RuntimeError, "resolve_spotify_runtime_credentials": None},
            },
        )

    def test_open_spotify_links_give_their_id(self) -> None:
        normalize = self.module.normalize_spotify_id
        self.assertEqual(normalize("https://open.spotify.com/track/abc123?si=x"), "abc123")
        self.assertEqual(normalize("open.spotify.com/playlist/p1", "playlist"), "p1")
        self.assertEqual(normalize("//open.spotify.com/track/abc123"), "abc123")
        self.assertEqual(normalize("https://OPEN.spotify.com:443/track/abc123"), "abc123")
        with self.assertRaises(self.module.SpotifyError):
            normalize("https://open.spotify.com/album/a1", "track")

    def test_other_hosts_are_not_read_as_spotify_links(self) -> None:
        normalize = self.module.normalize_spotify_id
        url = "https://evil.example/open.spotify.com/track/abc123"
        self.assertEqual(normalize(url), url)


class AchievementsImportFailureTests(unittest.TestCase):
    def test_response_names_the_failure_and_the_log_keeps_the_reason(self) -> None:
        module = _load("plugins/hermes-achievements/dashboard/plugin_api.py")
        with mock.patch.dict(sys.modules, {"hermes_state": None}), self.assertLogs(level="WARNING") as logs:
            result = module.scan_sessions()
        self.assertEqual(result["error"], "Could not import SessionDB")
        self.assertEqual(result["scan_meta"]["mode"], "failed")
        self.assertIn("hermes_state", "\n".join(logs.output))

    def test_scan_status_keeps_the_failure_text_in_the_log(self) -> None:
        module = _load("plugins/hermes-achievements/dashboard/plugin_api.py")
        failure = RuntimeError("cannot open /home/someone/.hermes/state.db")
        with mock.patch.object(module, "compute_all", side_effect=failure), self.assertLogs(level="ERROR") as logs:
            module._run_scan_and_update_cache(False)
        status = module._scan_status_payload()
        self.assertEqual(status["state"], "failed")
        self.assertNotIn("state.db", str(status["last_error"]))
        self.assertIn("state.db", "\n".join(logs.output))


KEY = "hc-0123456789abcdef-tail"


class HonchoKeyStateTests(unittest.TestCase):
    def setUp(self) -> None:
        self.module = _load(
            "plugins/memory/honcho/cli.py",
            {
                "hermes_constants": {"get_hermes_home": lambda: Path(".")},
                "plugins": {},
                "plugins.memory": {},
                "plugins.memory.honcho": {},
                "plugins.memory.honcho.client": {
                    "resolve_active_host": None,
                    "resolve_config_path": None,
                    "HOST": "hermes",
                },
                "hermes_cli": {},
                "hermes_cli.config": {"cfg_get": None},
            },
        )

    def test_key_state_shows_no_part_of_the_key(self) -> None:
        self.assertEqual(self.module.key_state(KEY), "set")
        self.assertEqual(self.module.key_state(""), "not set")

    def test_status_shows_no_part_of_the_key(self) -> None:
        import contextlib
        import io

        config = mock.MagicMock(api_key=KEY, enabled=False, raw={}, host="hermes")
        client = types.ModuleType("plugins.memory.honcho.client")
        client.HonchoClientConfig = mock.MagicMock(**{"from_global_config.return_value": config})
        client.get_honcho_client = None
        out = io.StringIO()
        with (
            mock.patch.dict(sys.modules, {"honcho": types.ModuleType("honcho"), client.__name__: client}),
            mock.patch.multiple(
                self.module,
                _read_config=lambda: {"apiKey": KEY},
                _config_path=lambda: Path("honcho.json"),
                _local_config_path=lambda: Path("honcho.json"),
                _active_profile_name=lambda: "default",
                _host_key=lambda: "hermes",
            ),
            contextlib.redirect_stdout(out),
        ):
            self.module.cmd_status(types.SimpleNamespace(all=False))
        self.assertIn("API key:        set", out.getvalue())
        self.assertNotIn(KEY[-4:], out.getvalue())
        self.assertNotIn(KEY[:6], out.getvalue())

    def _output_until_first_prompt(self, command, **patches) -> str:
        import contextlib
        import io

        def prompt(label, *_args, **_kwargs):
            if label == "Cloud or local?":
                return "cloud"
            raise StopAtPrompt

        out = io.StringIO()
        with (
            mock.patch.multiple(self.module, _read_config=lambda: {"apiKey": KEY}, _prompt=prompt, **patches),
            contextlib.redirect_stdout(out),
            self.assertRaises(StopAtPrompt),
        ):
            command(types.SimpleNamespace())
        return out.getvalue()

    def test_setup_shows_no_part_of_the_key(self) -> None:
        output = self._output_until_first_prompt(
            self.module.cmd_setup,
            _ensure_sdk_installed=lambda: True,
            _config_path=lambda: Path("honcho.json"),
            _local_config_path=lambda: Path("honcho.json"),
            _host_key=lambda: "hermes",
        )
        self.assertIn("Current API key: set", output)
        self.assertNotIn(KEY[-4:], output)

    def test_migrate_shows_no_part_of_the_key(self) -> None:
        output = self._output_until_first_prompt(self.module.cmd_migrate, _resolve_api_key=lambda _cfg: KEY)
        self.assertIn("Honcho API key already configured.", output)
        self.assertNotIn(KEY[-4:], output)


class HolographicRetrievalTests(unittest.TestCase):
    def setUp(self):
        root = "plugins/memory/holographic"
        db = sqlite3.connect(":memory:")
        self.addCleanup(db.close)
        db.row_factory = sqlite3.Row
        db.executescript(_load(f"{root}/store.py", {"holographic": {}})._SCHEMA)
        db.execute("INSERT INTO entities(name) VALUES ('Sydney')")
        for i, category in enumerate(["work's", "work's", "other", "work's"], 1):
            db.execute("INSERT INTO facts(content, category, hrr_vector) VALUES (?, ?, ?)",
                       (f"notes {i}", category, b"vector"))
            db.execute("INSERT INTO fact_entities VALUES (?, 1)", (i,))
        self.sql = []
        db.set_trace_callback(self.sql.append)
        self.decode = mock.Mock(return_value=1)
        self.encode = mock.Mock(return_value=1)
        module = _load(f"{root}/retrieval.py", {"holographic": {
            "_HAS_NUMPY": True, "bytes_to_phases": self.decode, "encode_text": self.encode,
            "encode_atom": mock.Mock(return_value=1), "bind": int.__add__, "unbind": int.__sub__,
            "similarity": lambda a, b: -1.0,
        }})
        self.retriever = module.FactRetriever(types.SimpleNamespace(_conn=db))

    def test_filters_before_scoring_and_reuses_query_vectors(self):
        r = self.retriever
        self.assertEqual(len(r.search("notes", category="work's")), 3)
        self.encode.assert_called_once_with("notes", 1024)
        for method, query in [(r.probe, "notes"), (r.related, "notes"), (r.reason, ["notes", "x"])]:
            rows = method(query, category="work's", limit=3)
            self.assertEqual([row["fact_id"] for row in rows], [1, 2, 4])
            self.assertTrue(all("hrr_vector" not in row for row in rows))

    def test_pairs_keep_tie_order_and_load_each_vector_once(self):
        pairs = self.retriever.contradict(category="work's", limit=2)
        self.assertEqual([(p["fact_a"]["fact_id"], p["fact_b"]["fact_id"]) for p in pairs],
                         [(1, 2), (1, 4)])
        self.assertEqual(pairs[0]["shared_entities"], ["sydney"])
        self.assertNotIn("hrr_vector", pairs[0]["fact_a"])
        self.assertEqual(self.decode.call_count, 3)
        self.assertEqual(sum("JOIN entities" in sql for sql in self.sql), 1)

    def test_dictionary_rows_preserve_entity_matches(self):
        db = self.retriever.store._conn
        expected = self.retriever.contradict()
        self.assertTrue(expected)
        db.row_factory = lambda cursor, row: {
            column[0]: value for column, value in zip(cursor.description, row)
        }
        self.assertEqual(self.retriever.contradict(), expected)

    def test_newest_fact_can_arrive_after_the_first_batch(self):
        db = self.retriever.store._conn
        db.execute("UPDATE facts SET updated_at = '2000-01-01'")
        db.executemany(
            "INSERT INTO facts(content, updated_at, hrr_vector) VALUES (?, ?, ?)",
            [(str(i), "2001-01-01", b"v") for i in range(498)],
        )
        db.execute("UPDATE facts SET updated_at = '2002-01-01' WHERE fact_id = 502")
        db.execute("INSERT INTO fact_entities VALUES (502, 1)")
        pairs = self.retriever.contradict()
        self.assertEqual([(p["fact_a"]["fact_id"], p["fact_b"]["fact_id"]) for p in pairs],
                         [(502, 1), (502, 2), (1, 2)])

    def test_sqlite_without_json_keeps_category_filter_and_other_errors_propagate(self):
        db = self.retriever.store._conn
        expected = self.retriever.contradict(category="work's")
        self.retriever.store._conn = mock.Mock(wraps=db)

        def execute(query, params):
            if "json_each" in query:
                raise sqlite3.OperationalError("no such table: json_each")
            return db.execute(query, params)

        self.retriever.store._conn.execute.side_effect = execute
        self.assertEqual(self.retriever.contradict(category="work's"), expected)
        self.retriever.store._conn = db
        db.execute("DROP TABLE fact_entities")
        with self.assertRaisesRegex(sqlite3.OperationalError, "fact_entities"):
            self.retriever.contradict()


class RealtimeSessionTests(unittest.TestCase):
    def test_failed_session_update_closes_the_socket(self):
        client = _load("plugins/google_meet/realtime/openai_client.py")
        socket = mock.Mock()
        socket.send.side_effect = ConnectionError("update failed")
        session = client.RealtimeSession(api_key="fake")
        with (
            mock.patch.object(client, "_require_websockets", return_value=mock.Mock(return_value=socket)),
            self.assertRaisesRegex(ConnectionError, "update failed"),
        ):
            session.connect()
        self.assertEqual(json.loads(socket.send.call_args.args[0])["type"], "session.update")
        socket.close.assert_called_once_with()
        session.close()
        socket.close.assert_called_once_with()


class MeetLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.bot = _load("plugins/google_meet/meet_bot.py")
        bridge = _load("plugins/google_meet/audio_bridge.py")
        self.page = mock.MagicMock()
        browser = mock.MagicMock()
        browser.new_context.return_value.new_page.return_value = self.page
        playwright = mock.MagicMock()
        playwright.return_value.__enter__.return_value.chromium.launch.return_value = browser
        self.session = mock.Mock()
        modules = _stub_modules({
            "playwright.sync_api": {"sync_playwright": playwright},
            "plugins.google_meet.audio_bridge": {"AudioBridge": bridge.AudioBridge},
            "plugins.google_meet.realtime.openai_client": {
                "RealtimeSession": mock.Mock(return_value=self.session), "RealtimeSpeaker": mock.Mock(),
            },
        })
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        env = {"HERMES_MEET_URL": "https://meet.google.com/abc-defg-hij", "HERMES_MEET_OUT_DIR": tmp.name,
               "HERMES_MEET_MODE": "realtime", "HERMES_MEET_REALTIME_KEY": "fake", "HERMES_MEET_DURATION": "1s"}
        self.pactl = mock.Mock(side_effect=[mock.Mock(stdout="21"), mock.Mock(stdout="22"), None, None])
        self.pump = mock.Mock()
        for patcher in (
            mock.patch.dict(sys.modules, modules), mock.patch.dict(os.environ, env, clear=True),
            mock.patch.object(self.bot.signal, "signal"), mock.patch.object(bridge.platform, "system", return_value="Linux"),
            mock.patch.object(bridge.subprocess, "run", self.pactl),
            mock.patch.object(bridge.subprocess, "Popen", return_value=self.pump),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def assert_unloaded(self):
        self.assertEqual([call.args[0] for call in self.pactl.call_args_list[2:]], [
            ["pactl", "unload-module", "22"], ["pactl", "unload-module", "21"]
        ])

    def test_navigation_failure_unloads_audio(self):
        self.page.goto.side_effect = RuntimeError("offline")
        self.assertEqual(self.bot.run_bot(), 4)
        self.assert_unloaded()

    def test_duration_expiry_stops_speaker_before_join(self):
        speaker = sys.modules["plugins.google_meet.realtime.openai_client"].RealtimeSpeaker.return_value
        thread = mock.Mock()
        stopped = []
        thread.join.side_effect = lambda timeout: stopped.append(speaker.run_until_stopped.call_args.args[0]())

        def start_thread(target, **kwargs):
            thread.start.side_effect = target
            return thread

        with mock.patch.object(self.bot, "_try_guest_name"), mock.patch.object(self.bot, "_click_join"), \
                mock.patch.object(self.bot.threading, "Thread", start_thread), \
                mock.patch.object(self.bot, "time", time=mock.Mock(side_effect=range(0, 1000, 10))):
            self.assertEqual(self.bot.run_bot(), 0)
        self.assertEqual(stopped, [True])
        self.session.close.assert_called_once()
        self.pump.terminate.assert_called_once()
        self.pump.wait.assert_called_once()
        self.assert_unloaded()


class MapResultTests(unittest.TestCase):
    def test_nearby_prints_one_json_value_across_mirrors(self):
        maps = _load("skills/productivity/maps/scripts/maps_client.py")
        maps.OVERPASS_URLS = ["https://one.invalid", "https://two.invalid"]
        args = types.SimpleNamespace(lat=1, lon=2, category="cafe", radius=300, limit=5)
        missing = HTTPError(maps.OVERPASS_URLS[0], 404, "missing", {}, None)
        self.addCleanup(missing.close)
        failures = [missing, URLError("offline")]
        for count in range(3):
            replies = failures[:count] + [io.BytesIO(b'{"elements":[]}')]
            with self.subTest(failures=count), redirect_stdout(io.StringIO()) as output, \
                    mock.patch.object(maps.urllib.request, "urlopen", side_effect=replies) as send, \
                    mock.patch.object(maps.time, "sleep"):
                if count == 2:
                    with self.assertRaises(SystemExit) as error:
                        maps.cmd_nearby(args)
                    self.assertEqual(error.exception.code, 1)
                    self.assertEqual(json.loads(output.getvalue())["status"], "error")
                else:
                    maps.cmd_nearby(args)
                    self.assertEqual(json.loads(output.getvalue())["count"], 0)
                self.assertEqual([call.args[0].full_url for call in send.call_args_list], maps.OVERPASS_URLS[:count + 1])

    def test_timezone_prefers_current_offset_and_falls_back_to_standard(self):
        maps = _load("skills/productivity/maps/scripts/maps_client.py")
        info = {"timeZone": "Australia/Adelaide", "standardUtcOffset": {"hours": 9, "minutes": 30}}
        for extra, expected in [({}, "+09:30"), ({"currentUtcOffset": None}, "+09:30"),
                                ({"currentUtcOffset": {"hours": 10, "minutes": 30}}, "+10:30"),
                                ({"currentUtcOffset": {"hours": 0}}, "+00:00")]:
            maps.http_get = mock.Mock(return_value={**info, **extra})
            with self.subTest(extra=extra), redirect_stdout(io.StringIO()) as output:
                maps.cmd_timezone(types.SimpleNamespace(lat=-35, lon=139))
                self.assertEqual(json.loads(output.getvalue())["utc_offset"], expected)


class MapsRouteTests(unittest.TestCase):
    def test_only_directions_request_steps_and_empty_routes_fail(self):
        maps = _load("skills/productivity/maps/scripts/maps_client.py")
        args = types.SimpleNamespace(origin=["A"], to=["B"], mode="walking")
        maps.geocode_single = lambda query: (1, 2, query) if query == "A" else (3, 4, query)
        maps.print_json = mock.Mock()
        maps.http_get = mock.Mock(return_value={"code": "Ok", "routes": [{"distance": 2500}]})
        url = f"{maps.OSRM_BASE}/foot/2,1;4,3?overview=false&steps="
        maps.cmd_distance(args)
        maps.http_get.assert_called_once_with(url + "false")
        self.assertEqual(maps.print_json.call_args.args[0]["distance_km"], 2.5)
        maps.cmd_directions(args)
        maps.http_get.assert_called_with(url + "true")
        self.assertEqual(maps.print_json.call_args.args[0]["step_count"], 0)
        maps.http_get.return_value = {"code": "Ok", "routes": []}
        with self.assertRaises(SystemExit):
            maps.cmd_distance(args)
        self.assertEqual(maps.print_json.call_args.args[0]["status"], "error")


class FalProviderTests(unittest.TestCase):
    def setUp(self):
        host = {
            "DEFAULT_ASPECT_RATIO": "1:1",
            "ImageGenProvider": object,
            "resolve_aspect_ratio": lambda value: value,
        }
        self.fal = _load("plugins/image_gen/fal/__init__.py", {"agent.image_gen_provider": host})
        self.provider = self.fal.FalImageGenProvider()

    def test_missing_pipeline_does_not_break_the_picker_or_generation(self):
        with mock.patch.dict(sys.modules, {"tools.image_generation_tool": None}):
            self.assertFalse(self.provider.is_available())
            self.assertEqual(self.provider.list_models(), [])
            self.assertIsNone(self.provider.default_model())
            with self.assertLogs(self.fal.logger, "WARNING"):
                result = self.provider.generate("test")
        self.assertFalse(result["success"])
        self.assertEqual(result["provider"], "fal")
        self.assertEqual(result["error_type"], "ModuleNotFoundError")

    def test_installed_pipeline_keeps_its_model_and_generation_options(self):
        tool = mock.Mock(return_value='{"success":true,"model":"chosen"}')
        pipeline = types.ModuleType("tools.image_generation_tool")
        pipeline.image_generate_tool = tool
        pipeline.check_fal_api_key = lambda: True
        pipeline.FAL_MODELS = {"chosen": {}}
        pipeline.DEFAULT_MODEL = "chosen"
        modules = _stub_modules({"tools": {"image_generation_tool": pipeline}})
        modules[pipeline.__name__] = pipeline
        with mock.patch.dict(sys.modules, modules):
            self.assertTrue(self.provider.is_available())
            self.assertEqual(self.provider.list_models()[0]["id"], self.provider.default_model())
            result = self.provider.generate("test", seed=0, num_images=None, ignored=True)
        tool.assert_called_once_with(prompt="test", aspect_ratio="1:1", seed=0)
        self.assertEqual(result["model"], "chosen")


class LinearCreateTests(unittest.TestCase):
    def test_create_resolves_names_and_refuses_missing_or_ambiguous_choices(self):
        api = _load("skills/productivity/linear/scripts/linear_api.py")
        argv = ["create-issue", "--team", "ENG", "--title", "Example"]
        options = ["--label", "Bug", "--assignee", "Alex"]
        teams = {"teams": {"nodes": [{"key": "ENG", "name": "Engineering", "id": "team"}]}}
        label = {"issueLabels": {"nodes": [{"id": "label"}]}}
        user = {"users": {"nodes": [{"id": "user"}]}}
        api.emit = mock.Mock()
        api.gql = mock.Mock(side_effect=[teams, label, user, {"issueCreate": {}}, teams, {"issueCreate": {}}])
        api.main(argv + options)
        calls = api.gql.call_args_list
        expected_label = {
            "name": {"eq": "Bug"},
            "isGroup": {"eq": False},
            "or": [{"team": {"id": {"eq": "team"}}}, {"team": {"null": True}}],
        }
        self.assertEqual(calls[1].args[1], {"filter": expected_label})
        self.assertEqual(calls[2].args[1], {"filter": {"name": {"eq": "Alex"}}})
        fields = {"teamId": "team", "title": "Example"}
        self.assertEqual(calls[3].args[1]["input"], {**fields, "labelIds": ["label"], "assigneeId": "user"})
        api.main(argv)
        self.assertEqual(api.gql.call_args.args[1]["input"], fields)
        for flag, kind, nodes in [
            ("--label", "issueLabels", []),
            ("--label", "issueLabels", [{"id": "a"}, {"id": "b"}]),
            ("--label", "issueLabels", [{"name": "Bug"}]),
            ("--label", "issueLabels", [None]),
            ("--assignee", "users", [{"id": "a"}, {"id": "b"}]),
            ("--assignee", "users", [{"id": ""}]),
            ("--assignee", "users", [{"id": 1}]),
        ]:
            api.gql = mock.Mock(side_effect=[teams, {kind: {"nodes": nodes}}])
            with self.subTest(flag=flag, nodes=nodes), mock.patch("sys.stderr", new_callable=io.StringIO) as err:
                with self.assertRaises(SystemExit):
                    api.main(argv + [flag, "Example"])
                self.assertIn(flag, err.getvalue())
                self.assertFalse(any("issueCreate" in call.args[0] for call in api.gql.call_args_list))


class MementoTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.cards = _load("optional-skills/productivity/memento-flashcards/scripts/memento_cards.py")
        self.cards.DATA_DIR = Path(directory.name)
        self.store = self.cards.CARDS_FILE = self.cards.DATA_DIR / "cards.json"
        self.cards._out = mock.Mock()

    def invoke(self, *args, ok=True):
        self.cards._out.reset_mock()
        with mock.patch.object(sys, "argv", ["memento", *args]):
            if ok:
                self.cards.main()
            else:
                with self.assertRaises(SystemExit) as failure:
                    self.cards.main()
                self.assertEqual(failure.exception.code, 1)
        self.cards._out.assert_called_once()
        result = self.cards._out.call_args.args[0]
        self.assertIs(result["ok"], ok)
        return result

    def test_only_a_missing_store_starts_empty(self):
        self.assertEqual(self.invoke("stats")["total"], 0)
        for contents in (b"{", b"\xff", b"{}", b'{"cards":{}}', b'{"cards":[null]}', b'{"cards":[],"version":2}'):
            with self.subTest(contents=contents):
                self.store.write_bytes(contents)
                self.invoke("add", "--question", "Q", "--answer", "A", ok=False)
                self.assertEqual(self.store.read_bytes(), contents)
        self.store.unlink()
        self.store.mkdir()
        self.invoke("list", ok=False)

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires a named pipe")
    def test_input_pipes_do_not_wait_for_a_writer(self):
        home = self.store.parent
        deck = home / "skills/productivity/memento-flashcards/data/cards.json"
        deck.parent.mkdir(parents=True)
        for path, args in [
            (home / "input.csv", ["import", "--file", str(home / "input.csv")]),
            (deck, ["list"]),
        ]:
            os.mkfifo(path)
            with self.subTest(path=path):
                process = subprocess.run(
                    [sys.executable, "-B", self.cards.__file__, *args],
                    env={"HERMES_HOME": str(home)}, capture_output=True, timeout=5, check=False,
                )
                self.assertEqual(process.returncode, 1)
                self.assertIn("regular file", json.loads(process.stdout)["error"])
                self.assertTrue(path.is_fifo())

    @unittest.skipUnless(hasattr(os, "mkfifo"), "requires a named pipe")
    def test_store_replaced_by_a_pipe_after_inspection(self):
        self.store.write_text('{"cards": []}', encoding="utf-8")
        real_open = os.open

        def replace_before_open(name, flags):
            self.assertTrue(flags & os.O_NONBLOCK)
            self.store.unlink()
            os.mkfifo(self.store)
            return real_open(name, flags)

        with mock.patch.object(os, "open", side_effect=replace_before_open):
            result = self.invoke("list", ok=False)
        self.assertIn("regular file", result["error"])
        self.assertTrue(self.store.is_fifo())

    def test_export_cannot_replace_the_store(self):
        folded = self.store.with_name(self.store.name.upper())
        self.invoke("export", "--output", str(folded), ok=False)
        self.assertFalse(folded.exists())
        self.invoke("export", "--output", str(self.store), ok=False)
        self.assertFalse(self.store.exists())
        self.invoke("add", "--question", "Q", "--answer", "A")
        before = self.store.read_bytes()
        self.invoke("export", "--output", str(self.store), ok=False)
        alias = self.store.with_suffix(".csv")
        self.cards.os.link(self.store, alias)
        self.invoke("export", "--output", str(alias), ok=False)
        self.assertEqual(self.store.read_bytes(), before)

    def test_export_rejects_link_loops(self):
        loop = self.store.with_name("loop")
        try:
            loop.symlink_to(loop.name)
        except OSError as error:
            self.skipTest(f"Symlink creation unavailable: {error}")
        self.invoke("export", "--output", str(loop), ok=False)
        self.invoke("export", "--output", str(loop / "backup.csv"), ok=False)
        self.assertTrue(loop.is_symlink())

    def test_failed_save_leaves_the_store_and_no_temporary_file(self):
        card = self.invoke("add", "--question", "Q", "--answer", "A")["card"]
        before = self.store.read_bytes()
        with mock.patch.object(self.cards.os, "replace", side_effect=OSError("busy")):
            self.invoke("rate", "--id", card["id"], "--rating", "easy", ok=False)
        self.assertEqual(list(self.store.parent.iterdir()), [self.store])
        self.assertEqual(self.store.read_bytes(), before)

    def test_failed_export_preserves_the_previous_backup(self):
        self.invoke("add", "--question", "Q", "--answer", "A")
        backup = self.store.with_suffix(".csv")
        backup.write_bytes(b"original")
        with mock.patch.object(self.cards.os, "replace", side_effect=OSError("busy")):
            self.invoke("export", "--output", str(backup), ok=False)
        self.assertEqual(backup.read_bytes(), b"original")
        self.assertEqual(set(self.store.parent.iterdir()), {self.store, backup})

    def test_transcript_errors_keep_the_json_contract(self):
        quiz = _load("optional-skills/productivity/memento-flashcards/scripts/youtube_quiz.py")
        quiz._out = mock.Mock()
        client = mock.Mock()
        modules = _stub_modules({"youtube_transcript_api": {"YouTubeTranscriptApi": client}})
        transcript = client.return_value.fetch.return_value
        for failure in (transcript.to_raw_data, client.return_value.fetch, client):
            failure.side_effect = ValueError("private fixture")
            with mock.patch.dict(sys.modules, modules), self.assertRaises(SystemExit) as result:
                quiz.cmd_fetch(types.SimpleNamespace(video_id="clip"))
            failure.side_effect = None
            self.assertEqual(result.exception.code, 1)
            error = quiz._out.call_args.args[0]
            self.assertEqual(error["error"], "transcript_unavailable")
            self.assertEqual(error["error_type"], "ValueError")
            self.assertNotIn("private fixture", error["message"])
            quiz._out.reset_mock()

    def test_quiz_is_atomic_and_deduplicated(self):
        quiz = ("add-quiz", "--video-id", "clip", "--questions")
        pair = '{"question":"Q","answer":"A"}'
        for invalid in ("null", pair, f'[{pair},{{}}]', '[{"question":" ","answer":"A"}]'):
            with self.subTest(invalid=invalid):
                self.invoke(*quiz, invalid, ok=False)
                self.assertFalse(self.store.exists())
        self.assertEqual(self.invoke(*quiz, f"[{pair}]")["created_count"], 1)
        self.assertEqual(self.invoke(*quiz, f"[{pair}]")["existing_count"], 1)

    def test_import_reports_skips_and_round_trips_quoted_fields(self):
        source = self.store.with_suffix(".csv")
        source.write_bytes(b'bad\n"Q,1","A\n1",Deck\n,missing\nQ2,"A\r2"\n')
        result = self.invoke("import", "--file", str(source))
        self.assertEqual((result["imported"], result["skipped"]), (2, 2))
        self.assertEqual(self.invoke("stats")["collections"], {"Deck": 1, "Imported": 1})
        self.assertEqual(self.invoke("due")["count"], 2)
        self.invoke("export", "--output", str(source))
        self.assertEqual(source.read_bytes(), b'"Q,1","A\n1",Deck\r\nQ2,"A\r2",Imported\r\n')
        self.invoke("import", "--file", str(source))
        self.assertEqual(self.invoke("list")["cards"][-1]["answer"], "A\r2")


class ParrotTemplateTests(unittest.TestCase):
    def setUp(self):
        class Upstream:
            def __init__(self, **fields):
                self.__dict__.update(fields)

            def __class_getitem__(cls, _parameters):
                return cls

        self.parrot = _load("optional-skills/research/darwinian-evolver/scripts/parrot_openrouter.py", {
            "openai": {"OpenAI": object},
            "darwinian_evolver.cli_common": dict.fromkeys((
                "build_hyperparameter_config_from_args", "register_hyperparameter_args", "parse_learning_log_view_type",
            )),
            "darwinian_evolver.evolve_problem_loop": {"EvolveProblemLoop": None},
            "darwinian_evolver.learning_log": {"LearningLogEntry": None},
            "darwinian_evolver.problem": dict.fromkeys((
                "EvaluationFailureCase", "EvaluationResult", "Evaluator", "Mutator", "Organism", "Problem",
            ), Upstream),
        })
        self.parrot._prompt_llm = self.llm = mock.Mock(side_effect=lambda prompt: prompt)

    def test_only_the_phrase_placeholder_is_replaced(self):
        code = "{{ 7 * 7 }} {{ phrase.__class__ }} {% for x in phrase %}x{% endfor %}"
        phrase = r"a\1 {{ phrase }}"
        organism = self.parrot.ParrotOrganism(prompt_template="{{ phrase }}|{{phrase}}|" + code)
        self.assertEqual(organism.run(phrase), f"{phrase}|{phrase}|{code}")

    def test_an_empty_prompt_is_not_sent(self):
        self.assertEqual(self.parrot.ParrotOrganism(prompt_template="").run("bla"), "")
        self.llm.assert_not_called()

    def test_mutation_passes_model_text_on_as_written(self):
        organism = self.parrot.ParrotOrganism(prompt_template="Say {{ phrase }} {{ 7 * 7 }}")
        failure = self.parrot.ParrotEvaluationFailureCase(phrase="{{ 1 + 1 }}", response="{% raw %}")
        self.llm.side_effect = ["Try this:\n```\n{{ 6 * 7 }} {{ phrase }}\n```\n", "no template"]
        mutate = self.parrot.ImproveParrotMutator().mutate
        self.assertEqual([new.prompt_template for new in mutate(organism, [failure], [])], ["{{ 6 * 7 }} {{ phrase }}"])
        for text in (organism.prompt_template, failure.phrase, failure.response):
            self.assertIn(f"\n```\n{text}\n```\n", self.llm.call_args.args[0])
        self.assertEqual(mutate(organism, [failure], []), [])


class KanbanSetupTests(unittest.TestCase):
    def test_invalid_script_leaves_every_output_alone(self):
        script = ROOT / "optional-skills/creative/kanban-video-orchestrator/scripts/bootstrap_pipeline.py"
        plan = {
            "slug": "demo", "tenant": "demo", "duration_s": 3, "aspect": "1:1",
            "resolution": "64x64", "fps": 12, "audio": {},
            "team": [{"profile": "director", "role": "director", "toolsets": ["kanban"],
                      "skills": [], "responsibilities": "Check the brief"}],
            "scenes": [{"n": 1, "time": "0:00-0:03", "content": "Demo", "tool": "sample"}],
            "deliverables": [{"format": "mp4", "resolution": "64x64"}],
        }
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "plan.json"
            outputs = [Path(folder) / name for name in ("setup.sh", "brief.md", "TEAM.md")]

            def render(title):
                source.write_text(json.dumps(dict(plan, title=title)), encoding="utf-8")
                return subprocess.run(
                    [sys.executable, "-I", "-B", script, source, "--brief-out", "brief.md", "--team-out", "TEAM.md"],
                    cwd=folder, capture_output=True, timeout=10, check=False,
                )

            def reject():
                result = render("Sample\0label")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn(b"NUL", result.stderr)

            reject()
            self.assertFalse(any(path.exists() for path in outputs))
            result = render("Sample label")
            self.assertEqual(result.returncode, 0, result.stderr)
            saved = [path.read_bytes() for path in outputs]
            for data in saved:
                self.assertIn(b"Sample label", data)
            reject()
            self.assertEqual([path.read_bytes() for path in outputs], saved)


class SkillEnvFileTests(unittest.TestCase):
    """A skill page must not tell the agent to load every stored key into a command."""

    WHOLE_FILE = re.compile(
        r"""\bload_dotenv\s*\(
        |(?:^|[\s;&|`(])(?:source|\.)\s+\S*(?:\.hermes|HERMES_HOME)\S*/\.env\b
        |\bcat\s+\S*(?:\.hermes|HERMES_HOME)\S*/\.env\b[^\n]*\bxargs\b""",
        re.MULTILINE | re.VERBOSE,
    )

    def test_pattern_finds_each_way_to_load_the_file(self):
        for text in (
            'load_dotenv(os.path.expanduser("~/.hermes/.env"))',
            "set -a; source ~/.hermes/.env",
            '. "${HERMES_HOME:-$HOME/.hermes}/.env"',
            "export $(cat ~/.hermes/.env | xargs)",
        ):
            with self.subTest(text=text):
                self.assertRegex(text, self.WHOLE_FILE)
        self.assertNotRegex("Store the token in the home. ~/.hermes/.env holds it.", self.WHOLE_FILE)

    def test_no_skill_page_loads_the_whole_file(self):
        folders = ("skills", "optional-skills", "website/docs/user-guide/skills")
        pages = [page for folder in folders for page in (ROOT / folder).rglob("*.md")]
        self.assertTrue(pages)
        found = [str(page.relative_to(ROOT)) for page in pages
                 if self.WHOLE_FILE.search(page.read_text(encoding="utf-8"))]
        self.assertEqual(found, [])


# Stands in for PyYAML: JSON is enough here, and like PyYAML the error quotes the text.
FAKE_YAML = """
import json

class YAMLError(Exception):
    pass

def safe_load(text):
    try:
        return json.loads(text) if text.strip() else None
    except ValueError:
        raise YAMLError("could not read: " + text) from None

def dump(data, **_options):
    return json.dumps(data)
"""


@unittest.skipIf(os.name == "nt" or shutil.which("bash") is None, "the scripts run under bash on Linux and macOS")
class SkillShellScriptTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.tmp = Path(directory.name)
        self.bin = self.tmp / "bin"
        # A quote and a space in the path must not reach the Python code or split an argument.
        self.home = self.tmp / "it's a home"
        for folder in (self.bin, self.home):
            folder.mkdir()
        self.config = self.home / "config.yaml"

    def stub(self, name, body):
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        path.chmod(0o755)

    def run_script(self, relative, *args, path=os.environ["PATH"]):
        env = {
            "HOME": str(self.home), "HERMES_HOME": str(self.home), "PYTHONPATH": str(self.tmp),
            "PATH": f"{self.bin}{os.pathsep}{path}",
        }
        return subprocess.run(
            [shutil.which("bash"), str(ROOT / relative), *args], cwd=self.tmp, env=env,
            capture_output=True, encoding="utf-8", timeout=60, check=False,
        )

    def set_up_touchdesigner(self):
        (self.tmp / "yaml.py").write_text(FAKE_YAML, encoding="utf-8")
        for tool in ("curl", "nc", "pgrep"):
            self.stub(tool, "exit 1")
        result = self.run_script("skills/creative/touchdesigner-mcp/scripts/setup.sh")
        return result.stdout + result.stderr

    def test_touchdesigner_entry_keeps_the_other_settings_and_a_backup(self):
        for original, kept in (
            (b'{"model": "example", "mcp_servers": {"other": {}}}', {"model": "example", "mcp_servers": {"other": {}}}),
            (b'{"mcp_servers": null}', {"mcp_servers": {}}),
            (b"", {"mcp_servers": {}}),
        ):
            with self.subTest(original=original):
                self.config.write_bytes(original)
                self.config.chmod(0o644)
                output = self.set_up_touchdesigner()
                self.assertIn("entry added to config", output)
                self.assertIn("Restart Hermes session", output)
                kept["mcp_servers"]["twozero_td"] = {
                    "url": "http://localhost:40404/mcp", "timeout": 120, "connect_timeout": 60,
                }
                self.assertEqual(json.loads(self.config.read_bytes()), kept)
                backup = self.home / "config.yaml.bak"
                self.assertEqual(backup.read_bytes(), original)
                self.assertEqual(set(self.home.iterdir()), {self.config, backup})
                for path in (self.config, backup):
                    self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_touchdesigner_setup_writes_through_a_linked_config(self):
        target = self.tmp / "shared.yaml"
        target.write_bytes(b"{}")
        self.config.symlink_to(target)
        self.assertIn("entry added to config", self.set_up_touchdesigner())
        self.assertTrue(self.config.is_symlink())
        self.assertIn("twozero_td", json.loads(target.read_bytes())["mcp_servers"])

    def test_touchdesigner_setup_leaves_unusable_settings_alone_and_unquoted(self):
        for contents in (
            f'{{"api_key": "{KEY}"'.encode(), f'["{KEY}"]'.encode(),
            f'{{"mcp_servers": ["{KEY}"]}}'.encode(), KEY.encode() + b"\xff",
        ):
            with self.subTest(contents=contents):
                self.config.write_bytes(contents)
                output = self.set_up_touchdesigner()
                self.assertIn("Could not update config", output)
                self.assertIn("manually", output)
                self.assertNotIn("Restart Hermes session", output)
                self.assertNotIn(KEY, output)
                self.assertEqual(self.config.read_bytes(), contents)
                self.assertEqual(list(self.home.iterdir()), [self.config])

    def test_touchdesigner_setup_cleans_up_when_a_write_fails(self):
        contents = json.dumps({"api_key": KEY}).encode()
        self.config.write_bytes(contents)
        backup = self.home / "config.yaml.bak"
        backup.mkdir()
        output = self.set_up_touchdesigner()
        self.assertIn("Could not update config", output)
        self.assertNotIn(KEY, output)
        self.assertEqual(self.config.read_bytes(), contents)
        self.assertEqual(set(self.home.iterdir()), {self.config, backup})

    def test_p5js_server_listens_on_loopback_in_the_chosen_folder(self):
        self.stub("python3", 'printf "%s\\n" "${PWD##*/}" "$@"')
        script = "skills/creative/p5js/scripts/serve.sh"
        for port in ("1", "65535"):
            with self.subTest(port=port):
                result = self.run_script(script, port, str(self.home))
                self.assertEqual(result.returncode, 0)
                self.assertEqual(result.stdout.splitlines()[-6:],
                                 [self.home.name, "-m", "http.server", port, "--bind", "127.0.0.1"])
        self.assertIn("http://127.0.0.1:8080\n", self.run_script(script).stdout)

    def test_p5js_server_does_not_start_with_a_bad_port_or_folder(self):
        for tool in ("npx", "python3"):
            self.stub(tool, "echo started")
        script = "skills/creative/p5js/scripts/serve.sh"
        for port in ("0", "080", "65536", "123456", "80a", "-1", "80 --bind 0.0.0.0"):
            with self.subTest(port=port):
                result = self.run_script(script, port)
                self.assertEqual((result.returncode, result.stdout), (1, ""))
                self.assertIn("invalid port", result.stderr)
        result = self.run_script(script, "8080", str(self.tmp / "missing"))
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn("directory not accessible", result.stderr)

    def test_p5js_server_uses_node_without_python_and_stops_without_either(self):
        script = "skills/creative/p5js/scripts/serve.sh"
        only_stubs = str(self.bin)
        result = self.run_script(script, path=only_stubs)
        self.assertEqual((result.returncode, result.stdout), (1, ""))
        self.assertIn("need python3 or npx", result.stderr)
        self.stub("npx", 'printf "%s\\n" "${PWD##*/}" "$@"')
        result = self.run_script(script, "3000", str(self.home), path=only_stubs)
        self.assertEqual(result.stdout.splitlines()[-4:],
                         [self.home.name, "serve", "--listen", "tcp://127.0.0.1:3000"])


class StopAtPrompt(Exception):
    pass


if __name__ == "__main__":
    unittest.main()
