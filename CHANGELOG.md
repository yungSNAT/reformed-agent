# Changelog

## Unreleased

- The release workflow builds a `.deb` and an `.rpm` for each Linux `gnu` target (`x86_64`,
  `aarch64`) from the release binary it already built. Each is listed in `SHA256SUMS`, signed
  with cosign, attested, and installed, run and removed in a clean Debian, Ubuntu, Fedora or
  Rocky Linux container before the release can be signed. They arrive with the next release,
  not v0.22.0.
