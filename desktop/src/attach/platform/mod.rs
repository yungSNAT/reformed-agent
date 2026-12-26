// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The control channel each platform's gateway serves for its profile.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub(crate) use unix::claimed;
#[cfg(unix)]
pub use unix::resolve;
#[cfg(windows)]
pub(crate) use windows::claimed;
#[cfg(windows)]
pub use windows::resolve;
