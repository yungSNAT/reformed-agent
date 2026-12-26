// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Owner-only creation of the turn record where the platform supports it.

use std::fs::OpenOptions;

#[cfg(unix)]
pub(super) fn owner_only(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

/// On Windows the record inherits the profile home's access control list.
#[cfg(not(unix))]
pub(super) fn owner_only(_options: &mut OpenOptions) {}
