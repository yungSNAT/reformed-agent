use super::*;

#[test]
fn quiet_pytest_reports_failure_without_a_banner() {
    for summary in [
        "1 failed, 2 passed in 0.02s",
        "2 passed, 1 error in 72.00s (0:01:12)",
    ] {
        assert!(detect_hidden_test_failure(
            "pytest -q | tee log",
            0,
            summary
        ));
        assert_eq!(
            summarize_diagnostic_header(summary).as_deref(),
            Some("[tests: 2 passed, 1 failed]")
        );
    }
    for prose in [
        "2 failed requests in 0.02s",
        "2 failed in staging",
        "2 failed in 0.1s on staging",
        "2 failed in 0.1s (1:2:3:4)",
        "2 failed in 0.1s (not a clock)",
        "2 failed in NaNs",
        "2 failed, 1 passed",
        "=== 1 failed",
        "1 failed ===",
        "=== +1 failed ===",
        "=== retrying 2 failed requests ===",
    ] {
        assert!(!detect_hidden_test_failure("pytest -q", 0, prose));
        assert_eq!(summarize_diagnostic_header(prose), None);
    }
}

#[test]
fn suite_load_failure_survives_passing_test_totals() {
    let output = "Test Suites: 1 failed, 1 passed, 2 total\nTests: 4 passed, 4 total";
    assert!(detect_hidden_test_failure("npm test", 0, output));
    assert_eq!(
        summarize_diagnostic_header(output).as_deref(),
        Some("[tests: 4 passed, 0 failed, suites failed: 1]")
    );
}

#[test]
fn js_test_prose_is_not_a_summary() {
    for line in [
        "Tests: 1 failed, 1 todo, 2 of 4 total",
        "Test Files  1 failed | 1 skipped (2)",
        "Tests\t1 failed.",
    ] {
        assert!(detect_hidden_test_failure("npm test", 0, line));
    }
    for prose in [
        "Tests covering 2 failed requests passed",
        "Tests: 2 failed requests passed",
        "Test Files  2 passed | 1 failed request recovered (3)",
        "Test Suites: 1 failed backup restored",
        "Tests: 1 failed, 2 of many total",
        "Tests: 1 failed (again)",
    ] {
        assert!(!detect_hidden_test_failure("npm test", 0, prose));
        assert_eq!(summarize_diagnostic_header(prose), None);
    }
}

#[test]
fn pytest_counts_only_reported_failures() {
    assert_eq!(summarize_diagnostic_header("2 deselected in 0.02s"), None);
    for line in [
        "1 failed, 2 skipped, 1 warning, 2 xfailed, 1 xpassed in 1s",
        "=== 1 failed, 2 skipped, 1 deselected, 1 rerun ===",
    ] {
        assert_eq!(
            summarize_diagnostic_header(line).as_deref(),
            Some("[tests: 0 passed, 1 failed, 2 skipped]")
        );
    }
}

#[test]
fn detects_hidden_failures_across_cargo_pytest_and_js_runners() {
    let cases = [
        (
            "cargo test | tee out.log",
            "running 2 tests\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n",
        ),
        (
            "cargo +nightly --manifest-path Cargo.toml -q nextest run | cat",
            "Summary [   0.250s] 5 tests run: 4 passed, 1 failed, 0 skipped\n",
        ),
        (
            "cargo-nextest run && echo ok",
            "Summary [   0.100s] 2 tests run: 1 passed, 1 failed\n",
        ),
        (
            "\"./pytest\" ; true",
            "=== 2 failed, 5 passed in 0.42s ===\n",
        ),
        ("'./py.test' || echo ok", "=== 1 error in 0.10s ===\n"),
        (
            "pytest-3 -q | tee pytest.log",
            "=== 2 errors in 0.15s ===\n",
        ),
        (
            "vitest run && echo ok",
            "      Tests  2 failed | 10 passed (12)\n",
        ),
        (
            "jest --ci | tee jest.log",
            "Tests:       1 failed, 12 passed, 13 total\n",
        ),
    ];
    for (cmd, output) in cases {
        assert!(
            detect_hidden_test_failure(cmd, 0, output),
            "expected hidden test failure detection for `{cmd}`"
        );
    }
}

#[test]
fn detects_hidden_failures_across_go_and_unittest_runners() {
    let cases = [
        (
            "go test ./... | tee go.log",
            "--- FAIL: TestWidget (0.01s)\n",
        ),
        ("gotestsum ; true", "FAIL\tgithub.com/example/pkg\t0.123s\n"),
        (
            "python3 -m unittest discover | tee unit.log",
            "Ran 4 tests in 0.01s\n\nFAILED (failures=1)\n",
        ),
        ("unittest && echo done", "FAILED (errors=2)\n"),
        ("go test ./... | cat", "FAIL\t"),
        ("jest | cat", "Test Suites: 1 failed, 1 total\n"),
        ("jest | cat", "Tests\t1 failed.\n"),
        (
            "cargo test | tee out.log",
            "\n\n  \nrunning...\r[2026-12-18T10:00:00Z] test result: FAILED. 0 passed; 1 failed\n",
        ),
    ];
    for (cmd, output) in cases {
        assert!(
            detect_hidden_test_failure(cmd, 0, output),
            "expected hidden test failure detection for `{cmd}`"
        );
    }
}

#[test]
fn handles_shell_wrappers_quotes_paths_and_redirections() {
    let cargo_fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let pytest_fail = "=== 1 failed in 0.1s ===\n";
    let unit_fail = "FAILED (unexpected successes=1, skipped=2)\n";
    let cases = [
        ("env FOO=1 -u BAR --chdir /tmp cargo test | cat", cargo_fail),
        ("env -i -- ./pytest ; true", pytest_fail),
        (
            "timeout -k 5 --signal=TERM 30s cargo t | tee log",
            cargo_fail,
        ),
        ("timeout -- 60s \"/opt/my tools/pytest\" -q", pytest_fail),
        (
            "sudo -u dev nice -n 5 time -p stdbuf -o L nohup exec rtk pytest",
            pytest_fail,
        ),
        ("uv --directory backend run pytest", pytest_fail),
        ("poetry -C dir run pytest", pytest_fail),
        ("pipenv --python 3.11 run pytest", pytest_fail),
        ("command -p pytest || true", pytest_fail),
        ("command -- pytest ; true", pytest_fail),
        (
            "uv --quiet run --with httpx pytest | tee out.log",
            pytest_fail,
        ),
        ("poetry run python3.12 -u -W ignore -m unittest", unit_fail),
        ("py -3 -m pytest && echo ok", pytest_fail),
        ("_X=1 FOO_BAR=2 command -p pytest", pytest_fail),
        ("cargo +nightly --color always test", cargo_fail),
        ("C:\\venv\\Scripts\\PYTEST.EXE ; true", pytest_fail),
        ("\"C:\\Program Files\\pytest.exe\" | cat", pytest_fail),
        ("/opt/my\\ tools/pytest ; true", pytest_fail),
        ("(\"./pytest\") | tee out.log", pytest_fail),
        ("{ pytest; } || true", pytest_fail),
        ("! cargo test", cargo_fail),
        ("2>&1 > out.log cargo \\\ntest | cat", cargo_fail),
        ("< /dev/null &>out.log pytest", pytest_fail),
        ("FOO=\"a\\\"b\\\\c\" cargo test | cat", cargo_fail),
        ("; ;   cargo  test & echo ok", cargo_fail),
    ];
    for (cmd, output) in cases {
        assert!(
            detect_hidden_test_failure(cmd, 0, output),
            "wrapper/path command should detect hidden failure: `{cmd}`"
        );
    }
}

#[test]
fn node_option_values_are_not_the_test_script() {
    for flag in [
        "-C",
        "--conditions",
        "-r",
        "--require",
        "--import",
        "--loader",
        "--experimental-loader",
    ] {
        let command = format!("node {flag} ./setup.js node_modules/.bin/jest");
        assert!(
            detect_hidden_test_failure(&command, 0, "Tests: 1 failed"),
            "{command}"
        );
        let other = format!("node {flag} jest ./app.js");
        assert!(
            !detect_hidden_test_failure(&other, 0, "Tests: 1 failed"),
            "{other}"
        );
    }
    assert!(detect_hidden_test_failure(
        "node --no-warnings --require=./init.js --import a --loader b ./node_modules/vitest/vitest.mjs",
        0,
        "Tests: 1 failed",
    ));
}

#[test]
fn eval_stdin_and_lookup_flags_do_not_trigger_runner_detection() {
    let js_cmds = "node -e jest|node --eval jest|node --eval=1 jest|\
        node -p vitest|node --print vitest|node --print=1 vitest|\
        node -pe jest|node -ep jest|node - jest";
    for cmd in js_cmds.split('|') {
        assert!(
            !detect_hidden_test_failure(cmd, 0, "Tests: 1 failed"),
            "{cmd}"
        );
    }
    let py_cmds = "python3 -c'print(1)' -m pytest|python3 -- -m pytest|\
        python3 - -m pytest|command -pv pytest|command -pV pytest";
    for cmd in py_cmds.split('|') {
        assert!(
            !detect_hidden_test_failure(cmd, 0, "=== 1 failed in 0.1s ==="),
            "{cmd}"
        );
    }
}

#[test]
fn handles_js_package_runners_and_node_invocations() {
    let js_fail = "Test Files  1 failed | 2 passed (3)\n";
    let cases = [
        "2>> err.log \"./node_modules/.bin/vitest.cmd\" run",
        "npx -p vitest vitest run ; true",
        "pnpx jest.bat && echo ok",
        "bunx vitest | cat",
        "npm test | tee out.log",
        "npm --prefix ./pkg test | tee log",
        "npm --prefix=./pkg test",
        "npm -w frontend run test",
        "pnpm --filter frontend test",
        "yarn --cwd frontend test",
        "npm t ; true",
        "npm --silent run test:unit && echo ok",
        "pnpm run test-ci || true",
        "npm exec --offline -- vitest run",
        "pnpm exec -- vitest run",
        "pnpm dlx jest",
        "yarn jest | cat",
        "node --experimental-vm-modules ./node_modules/vitest/vitest.mjs",
        "node ./node_modules/jest/jest.cjs",
        "node ./node_modules/jest/jest.js",
    ];
    for cmd in cases {
        assert!(
            detect_hidden_test_failure(cmd, 0, js_fail),
            "JS runner command should detect hidden failure: `{cmd}`"
        );
    }
}

#[test]
fn option_values_are_not_test_commands() {
    for cmd in [
        "npm --prefix test start",
        "pnpm -F jest build",
        "yarn --cwd vitest",
        "npm --prefix",
    ] {
        assert!(!detect_hidden_test_failure(cmd, 0, "Tests: 1 failed"));
    }
    assert!(!detect_hidden_test_failure(
        "uv --directory run pytest",
        0,
        "1 failed in 0.01s"
    ));
}

#[test]
fn rejects_nonzero_exits_and_empty_streams() {
    let cargo_fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    for code in [1, -1, 101] {
        assert!(
            !detect_hidden_test_failure("cargo test | tee out.log", code, cargo_fail),
            "non-zero exit code {code} must not trigger hidden failure warning"
        );
    }
    assert!(
        !detect_hidden_test_failure("cargo test", 0, ""),
        "empty stream must not trigger warning"
    );
}

#[test]
fn rejects_passing_cargo_and_pytest_runs() {
    let passing = [
        (
            "cargo test | tee out.log",
            "test result: ok. 12 passed; 0 failed; 0 ignored\n",
        ),
        (
            "cargo nextest run",
            "Summary [0.1s] 5 tests run: 5 passed, 0 failed\n",
        ),
        (
            "pytest | tee out.log",
            "=== 0 failed, 5 passed in 0.12s ===\n",
        ),
        (
            "pytest | tee out.log",
            "=== 0 errors, 5 passed in 0.12s ===\n",
        ),
        ("pytest | tee out.log", "=== test session starts ===\n"),
        ("pytest | tee out.log", "2 failed without banner\n"),
        (
            "pytest | tee out.log",
            "=== +1 failed, -1 failed, 0.5 failed ===\n",
        ),
        (
            "pytest | tee out.log",
            "=== 999999999999999999999999999 failed ===\n",
        ),
    ];
    for (cmd, output) in passing {
        assert!(
            !detect_hidden_test_failure(cmd, 0, output),
            "passing/zero-fail output must not false-positive for `{cmd}`: `{output}`"
        );
    }
}

#[test]
fn rejects_passing_js_go_and_unittest_runs() {
    let passing = [
        (
            "jest | tee out.log",
            "Tests:       0 failed, 12 passed, 12 total\n",
        ),
        ("vitest run", "      Tests  0 failed | 10 passed (10)\n"),
        ("jest", "TestsRunning 1 failed\n"),
        (
            "go test ./...",
            "--- PASS: TestFoo (0.00s)\nok  \tpkg\t0.01s\n",
        ),
        ("python -m unittest", "Ran 5 tests in 0.01s\n\nOK\n"),
        ("python -m unittest", "FAILED (failures=0, skipped=2)\n"),
        (
            "python -m unittest",
            "FAILED (bad, failures=abc, unknown=5)\n",
        ),
        ("python -m unittest", "FAILED (unclosed\n"),
    ];
    for (cmd, output) in passing {
        assert!(
            !detect_hidden_test_failure(cmd, 0, output),
            "passing/zero-fail output must not false-positive for `{cmd}`: `{output}`"
        );
    }
}

#[test]
fn rejects_non_test_shell_and_runtime_commands() {
    let cargo_fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let pytest_fail = "=== 1 failed in 0.1s ===\n";
    let go_fail = "--- FAIL: TestFoo (0.01s)\nFAIL\tpkg\t0.1s\n";
    let unit_fail = "FAILED (failures=1)\n";
    let non_test = [
        ("", cargo_fail),
        ("   ", cargo_fail),
        ("echo \"test result: FAILED.\"", cargo_fail),
        ("printf '=== 1 failed ===\\n'", pytest_fail),
        ("cat pytest.log", pytest_fail),
        ("grep \"FAIL\\t\" go.log", go_fail),
        ("cargo build | tee build.log", cargo_fail),
        ("cargo --version", cargo_fail),
        ("go build ./...", go_fail),
        ("go", go_fail),
        ("python3 -c \"print('FAILED (failures=1)')\"", unit_fail),
        ("python3 script.py", unit_fail),
        ("python3 script.py -m pytest", pytest_fail),
        ("python3 -c -m pytest", pytest_fail),
        ("command -p", pytest_fail),
        ("command -p -v pytest", pytest_fail),
        ("1BAD=1 pytest", pytest_fail),
        ("BAD-NAME=1 pytest", pytest_fail),
        ("=val pytest", pytest_fail),
        ("python3 -m http.server", pytest_fail),
        ("python3 -V", pytest_fail),
        ("python-config -m pytest", pytest_fail),
        ("command -v pytest", pytest_fail),
        ("command -V pytest", pytest_fail),
    ];
    for (cmd, output) in non_test {
        assert!(
            !detect_hidden_test_failure(cmd, 0, output),
            "non-test command must not false-positive: `{cmd}`"
        );
    }
}

#[test]
fn rejects_non_test_js_wrappers_malformed_shell_and_cross_runner_output() {
    let cargo_fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let pytest_fail = "=== 1 failed in 0.1s ===\n";
    let js_fail = "Tests:       1 failed, 5 passed, 6 total\n";
    let go_fail = "--- FAIL: TestFoo (0.01s)\nFAIL\tpkg\t0.1s\n";
    let cases = [
        ("npm run build", js_fail),
        ("npm install", js_fail),
        ("npm --version", js_fail),
        ("yarn t", js_fail),
        ("npm exec --offline -- echo jest", js_fail),
        ("pnpm exec echo hi", js_fail),
        ("pnpm exec", js_fail),
        ("node app.js", js_fail),
        ("node -v", js_fail),
        ("uv sync", pytest_fail),
        ("uv --quiet", pytest_fail),
        ("uv run --with", pytest_fail),
        ("cargo --config", cargo_fail),
        ("python -W", pytest_fail),
        ("command -p -V pytest", pytest_fail),
        ("uv run echo '=== 1 failed ==='", pytest_fail),
        ("echo ok # | pytest", pytest_fail),
        ("cargo test \"unclosed", cargo_fail),
        ("FOO=1", cargo_fail),
        ("1BAD=1", cargo_fail),
        ("=val", cargo_fail),
        ("> out.log", cargo_fail),
        ("timeout 30", cargo_fail),
        ("timeout", cargo_fail),
        ("cargo test | cat", go_fail),
    ];
    for (cmd, output) in cases {
        assert!(
            !detect_hidden_test_failure(cmd, 0, output),
            "command must not false-positive: `{cmd}`"
        );
    }
    assert!(
        detect_hidden_test_failure("cargo test && go test ./...", 0, go_fail),
        "compound command must detect failure from second runner"
    );
}

#[test]
fn handles_wrapper_value_flags_redirs_and_shell_keywords() {
    let cargo_fail = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let pytest_fail = "=== 1 failed in 0.1s ===\n";
    let js_fail = "Tests:       1 failed, 5 passed, 6 total\n";
    for (cmd, out) in [
        ("npm exec --package foo -- vitest run", js_fail),
        ("npm exec -w frontend vitest", js_fail),
        ("pnpm dlx -p foo jest", js_fail),
        ("exec -c pytest | tee log", pytest_fail),
        ("exec -a custom cargo test | tee log", cargo_fail),
        ("uv run --group dev pytest", pytest_fail),
        ("&>> out.log cargo test", cargo_fail),
        ("<<- EOF cargo test", cargo_fail),
        ("<< EOF cargo test", cargo_fail),
        ("<<< input cargo test", cargo_fail),
        ("if cargo test; then echo ok; fi", cargo_fail),
    ] {
        assert!(
            detect_hidden_test_failure(cmd, 0, out),
            "must detect failure for `{cmd}`"
        );
    }
    for (cmd, out) in [
        ("npm exec --package vitest -- echo hi", js_fail),
        ("uv run --group pytest echo hi", pytest_fail),
    ] {
        assert!(
            !detect_hidden_test_failure(cmd, 0, out),
            "must not false-positive for `{cmd}`"
        );
    }
}
