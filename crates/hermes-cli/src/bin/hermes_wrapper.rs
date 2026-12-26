// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

#[path = "hermes.rs"]
mod launcher;

fn main() {
    launcher::run()
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "hermes_coverage_gen.rs"]
mod coverage_gen_bin_hermes;
