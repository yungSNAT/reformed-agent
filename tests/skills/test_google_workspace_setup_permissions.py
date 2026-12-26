# SPDX-License-Identifier: MIT
# Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

"""Regression tests for Google Workspace OAuth token permissions."""

import importlib.util
import json
import os
import sys
import types
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(os.name != "posix", reason="file modes are POSIX")


SCRIPT_PATH = (
    Path(__file__).resolve().parents[2]
    / "skills/productivity/google-workspace/scripts/setup.py"
)


class FakeCredentials:
    granted_scopes = None

    def to_json(self):
        return json.dumps(
            {
                "token": "access-token",
                "refresh_token": "refresh-token",
                "token_uri": "https://oauth2.googleapis.com/token",
                "client_id": "client-id",
                "client_secret": "client-secret",
            }
        )


class FakeFlow:
    def __init__(self, *args, **kwargs):
        self.credentials = FakeCredentials()

    @classmethod
    def from_client_secrets_file(cls, *args, **kwargs):
        return cls()

    def fetch_token(self, **kwargs):
        return None


@pytest.fixture
def setup_module(monkeypatch, tmp_path):
    google_auth_module = types.ModuleType("google_auth_oauthlib")
    flow_module = types.ModuleType("google_auth_oauthlib.flow")
    flow_module.Flow = FakeFlow
    google_auth_module.flow = flow_module
    monkeypatch.setitem(sys.modules, "google_auth_oauthlib", google_auth_module)
    monkeypatch.setitem(sys.modules, "google_auth_oauthlib.flow", flow_module)

    spec = importlib.util.spec_from_file_location(
        "google_workspace_setup_permissions_test",
        SCRIPT_PATH,
    )
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(module)

    monkeypatch.setattr(module, "_ensure_deps", lambda: None)
    monkeypatch.setattr(module, "CLIENT_SECRET_PATH", tmp_path / "google_client_secret.json")
    monkeypatch.setattr(module, "TOKEN_PATH", tmp_path / "google_token.json")
    monkeypatch.setattr(module, "PENDING_AUTH_PATH", tmp_path / "google_oauth_pending.json")

    module.CLIENT_SECRET_PATH.write_text('{"installed": {}}', encoding="utf-8")
    module.PENDING_AUTH_PATH.write_text(
        json.dumps({"state": "state", "code_verifier": "verifier"}),
        encoding="utf-8",
    )
    return module


def test_auth_code_exchange_creates_owner_only_token(setup_module):
    setup_module.exchange_auth_code("authorization-code")

    assert setup_module.TOKEN_PATH.stat().st_mode & 0o777 == 0o600


def test_auth_code_exchange_repairs_existing_token_permissions(setup_module):
    setup_module.TOKEN_PATH.write_text('{"token": "old"}', encoding="utf-8")
    setup_module.TOKEN_PATH.chmod(0o644)

    setup_module.exchange_auth_code("authorization-code")

    assert setup_module.TOKEN_PATH.stat().st_mode & 0o777 == 0o600


def test_interrupted_serialization_preserves_existing_token(
    setup_module,
    monkeypatch,
):
    original = '{"token": "existing-refresh-token"}'
    setup_module.TOKEN_PATH.write_text(original, encoding="utf-8")
    storage_module = sys.modules[setup_module.write_private_json.__module__]

    def fail_during_dump(data, file, indent):
        file.write('{"token":')
        raise RuntimeError("simulated interruption")

    monkeypatch.setattr(storage_module.json, "dump", fail_during_dump)

    with pytest.raises(RuntimeError, match="simulated interruption"):
        setup_module.write_private_json(
            setup_module.TOKEN_PATH,
            {"token": "replacement"},
        )

    assert setup_module.TOKEN_PATH.read_text(encoding="utf-8") == original
    assert list(setup_module.TOKEN_PATH.parent.glob("google_token.tmp.*")) == []


def test_setup_refresh_repairs_existing_token_permissions(
    setup_module,
    monkeypatch,
):
    class RefreshingCredentials:
        expired = True
        refresh_token = "refresh-token"
        valid = False

        def refresh(self, request):
            self.expired = False
            self.valid = True

        def to_json(self):
            return FakeCredentials().to_json()

    class CredentialsFactory:
        @staticmethod
        def from_authorized_user_file(filename):
            assert filename == str(setup_module.TOKEN_PATH)
            return RefreshingCredentials()

    google_module = types.ModuleType("google")
    oauth2_module = types.ModuleType("google.oauth2")
    credentials_module = types.ModuleType("google.oauth2.credentials")
    credentials_module.Credentials = CredentialsFactory
    auth_module = types.ModuleType("google.auth")
    transport_module = types.ModuleType("google.auth.transport")
    requests_module = types.ModuleType("google.auth.transport.requests")
    requests_module.Request = lambda: object()

    monkeypatch.setitem(sys.modules, "google", google_module)
    monkeypatch.setitem(sys.modules, "google.oauth2", oauth2_module)
    monkeypatch.setitem(sys.modules, "google.oauth2.credentials", credentials_module)
    monkeypatch.setitem(sys.modules, "google.auth", auth_module)
    monkeypatch.setitem(sys.modules, "google.auth.transport", transport_module)
    monkeypatch.setitem(sys.modules, "google.auth.transport.requests", requests_module)

    setup_module.TOKEN_PATH.write_text('{"token": "old"}', encoding="utf-8")
    setup_module.TOKEN_PATH.chmod(0o644)

    assert setup_module.check_auth() is True
    assert setup_module.TOKEN_PATH.stat().st_mode & 0o777 == 0o600


def test_client_secret_is_stored_owner_only(setup_module, tmp_path):
    src = tmp_path / "downloaded_client_secret.json"
    src.write_text('{"installed": {"client_id": "id", "client_secret": "s"}}', encoding="utf-8")
    setup_module.CLIENT_SECRET_PATH.chmod(0o644)

    setup_module.store_client_secret(str(src))

    assert setup_module.CLIENT_SECRET_PATH.stat().st_mode & 0o777 == 0o600
    assert json.loads(setup_module.CLIENT_SECRET_PATH.read_text(encoding="utf-8"))["installed"]["client_id"] == "id"


def test_pending_auth_is_saved_owner_only(setup_module):
    setup_module.PENDING_AUTH_PATH.unlink()

    setup_module._save_pending_auth(state="s", code_verifier="v")

    assert setup_module.PENDING_AUTH_PATH.stat().st_mode & 0o777 == 0o600
    assert json.loads(setup_module.PENDING_AUTH_PATH.read_text(encoding="utf-8"))["code_verifier"] == "v"


@pytest.mark.parametrize("gws", [True, False])
def test_docs_name_further_tabs_and_append_refuses_them(tmp_path, monkeypatch, capsys, gws):
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    spec = importlib.util.spec_from_file_location(
        "google_api_tabs_test", SCRIPT_PATH.with_name("google_api.py")
    )
    api = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(api)

    def tab(title, text, children=()):
        paragraph = {"elements": [{"textRun": {"content": text}}]}
        content = [{"endIndex": len(text) + 1, "paragraph": paragraph}]
        return {
            "tabProperties": {"title": title},
            "documentTab": {"body": {"content": content}},
            "childTabs": list(children),
        }

    doc = {"title": "Plan", "documentId": "doc-1"}
    writes = []

    def run_gws(parts, *, params=None, body=None):
        if parts[-1] == "get":
            assert params == {"documentId": "doc-1", "includeTabsContent": True}
            return dict(doc)
        writes.append(body["requests"][0]["insertText"])
        return {}

    class Documents:
        def documents(self):
            return self

        def get(self, **params):
            return types.SimpleNamespace(execute=lambda: run_gws(["get"], params=params))

        def batchUpdate(self, documentId, body):
            return types.SimpleNamespace(execute=lambda: run_gws(["batchUpdate"], body=body))

    monkeypatch.setattr(api, "_gws_binary", lambda: "gws" if gws else None)
    monkeypatch.setattr(api, "_run_gws", run_gws)
    monkeypatch.setattr(api, "build_service", lambda *_: Documents())
    args = types.SimpleNamespace(doc_id="doc-1", text="More")

    doc["tabs"] = [tab("One", "First\n", [tab("Nested", "Second\n")]), tab("Last", "Third\n")]
    api.docs_get(args)
    result = json.loads(capsys.readouterr().out)
    assert result["body"] == "First\n"
    assert result["warning"].endswith(": Nested, Last")
    with pytest.raises(SystemExit) as stopped:
        api.docs_append(args)
    assert stopped.value.code == 1
    assert "Nested, Last" in capsys.readouterr().err
    assert writes == []

    # One tab, or a reply with no `tabs` at all, reads and writes as before.
    doc["tabs"] = [tab("One", "First\n")]
    for legacy in (False, True):
        if legacy:
            doc["body"] = doc.pop("tabs")[0]["documentTab"]["body"]
        api.docs_get(args)
        result = json.loads(capsys.readouterr().out)
        assert result == {"title": "Plan", "documentId": "doc-1", "body": "First\n"}
        api.docs_append(args)
        assert json.loads(capsys.readouterr().out)["status"] == "appended"
        assert writes.pop() == {"location": {"index": 6}, "text": "More\n"}
    if gws:
        return

    # A client package from before tabs reads on with a warning, and does not write.
    def old_get(self, **params):
        if "includeTabsContent" in params:
            raise TypeError(fault)
        assert params == {"documentId": "doc-1"}
        return types.SimpleNamespace(execute=lambda: dict(doc))

    monkeypatch.setattr(Documents, "get", old_get)
    for name in ("includeTabsContent", '"includeTabsContent"'):
        fault = f"Got an unexpected keyword argument {name}"
        api.docs_get(args)
        result = json.loads(capsys.readouterr().out)
        assert result["body"] == "First\n"
        assert "other tabs may be missing" in result["warning"]
        with pytest.raises(SystemExit) as stopped:
            api.docs_append(args)
        assert stopped.value.code == 1
        assert "Nothing was written" in capsys.readouterr().err
        assert writes == []

    # Any other fault is not taken for an old package.
    fault = 'Parameter "documentId" does not match the pattern'
    with pytest.raises(TypeError, match="does not match"):
        api.docs_get(args)


def test_gws_bridge_refresh_writes_token_owner_only(monkeypatch, tmp_path):
    import io
    import urllib.request

    hermes_home = tmp_path / ".hermes"
    hermes_home.mkdir()
    monkeypatch.setenv("HERMES_HOME", str(hermes_home))
    spec = importlib.util.spec_from_file_location(
        "gws_bridge_permissions_test", SCRIPT_PATH.with_name("gws_bridge.py")
    )
    bridge = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(bridge)

    token_path = bridge.get_token_path()
    token_path.write_text("{}", encoding="utf-8")
    token_path.chmod(0o644)
    monkeypatch.setattr(
        urllib.request,
        "urlopen",
        lambda req, timeout=None: io.BytesIO(b'{"access_token": "new", "expires_in": 3600}'),
    )

    bridge.refresh_token(
        {
            "client_id": "id",
            "client_secret": "secret",
            "refresh_token": "refresh",
            "token_uri": "https://oauth2.googleapis.com/token",
        }
    )

    assert token_path.stat().st_mode & 0o777 == 0o600
    assert json.loads(token_path.read_text(encoding="utf-8"))["token"] == "new"
