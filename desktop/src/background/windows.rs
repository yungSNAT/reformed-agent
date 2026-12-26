// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Opening the saved choice on Windows. The mutation job runs on Linux, where this file is not
//! compiled, so `desktop/.cargo/mutants.toml` excludes it.

use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use super::FILE;

/// Opens the choice without following a link, and refuses a file that has another name.
pub(super) fn open_flag(home: &Path) -> io::Result<File> {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let file = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(home.join(FILE))?;
    if hermes_config::file_identity_from_file(&file).is_none_or(|id| id.links != 1) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}
