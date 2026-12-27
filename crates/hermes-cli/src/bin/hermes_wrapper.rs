// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "hermes.rs"]
mod launcher;

fn main() {
    launcher::run()
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "hermes_coverage_gen.rs"]
mod coverage_gen_bin_hermes;
