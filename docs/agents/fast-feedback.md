# Run focused checks with fewer builds

When several tests share a crate, target and feature set, give their full
names to one test process. For example, from the repository root run

```bash
cargo test --locked -p hermes-tools --lib -- --exact \
  backends::file::tests::fuzzy_block_anchor_rejects_a_dissimilar_middle \
  backends::file::tests::fuzzy_find_does_not_replace_an_unrelated_line
```

Check that each requested name reports `ok`. Cargo can exit successfully
when a filter matches nothing or a test reports `ignored`. For an ignored
test, follow its setup instructions and run it separately with `--ignored`
after `--` if it is safe to run directly.

To discover names, use
`cargo test --locked -p hermes-tools --lib -- --list`. To check a whole
module in one pass, use `cargo test --locked -p hermes-tools --lib backends::file::`.

Use separate runs for incompatible features, different environments or
tests that need fresh process state. Keep required serial test settings.
For integration tests use the relevant `--test` target in place of `--lib`.

## Avoid waiting on the same work twice

- Reuse the checkout and its build directory across edits. Run a build and
  a check that share a Cargo lock in sequence. A test run builds its own
  targets, so build a binary separately only when another step needs it.
- Read the relevant files and the diff together. Use `git diff --stat` to
  locate broad changes and `git diff -- <paths>` to inspect the affected code.
- Check all jobs on the same pull request head together. Wait for a status
  change before fetching logs. If a job fails, read its failing step first.

Focused tests give early feedback. Run the [required repository checks](../../AGENTS.md#verification--parity-commands)
before submitting the change.
