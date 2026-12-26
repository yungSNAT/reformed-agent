// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Output for a Windows program without a console of its own, such as the desktop app.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::ptr;

use windows_sys::core::PCWSTR;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE,
};

/// The type of `MessageBoxW`.
type MessageBox =
    unsafe extern "system" fn(HWND, PCWSTR, PCWSTR, MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT;

/// Lets this process print in the terminal that started it, when there is one.
///
/// Call it only before printing and exiting: closing that terminal ends every process in it.
pub fn attach_parent_console() {
    // SAFETY: AttachConsole takes a process ID and no pointers. It fails without any effect when
    // the parent has no console or this process already has one.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Shows `message` in a message box when nothing can read stderr, and waits until it is closed.
/// Otherwise returns at once, so that the caller can print the message.
pub fn show_error_without_console(title: &str, message: &str) {
    attach_parent_console();
    show_unless(can_write(&io::stderr()), title, message, MessageBoxW);
}

/// Shows the message with `show` unless the caller can print it. A test passes its own `show`,
/// because a message box waits for someone to close it.
fn show_unless(can_print: bool, title: &str, message: &str, show: MessageBox) {
    if can_print {
        return;
    }
    let (title, message) = (wide(title), wide(message));
    // SAFETY: both strings end in NUL and outlive the call. A null owner window is allowed.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        show(
            ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// Whether `stream` leads anywhere. A program started from the Start menu has no standard handles,
/// or ones that are not open.
fn can_write(stream: &(impl AsHandle + AsRawHandle)) -> bool {
    !stream.as_raw_handle().is_null() && stream.as_handle().try_clone_to_owned().is_ok()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[test]
    fn an_open_stderr_gets_the_message_instead_of_a_message_box() {
        // A message box would wait here for someone to close it.
        show_error_without_console("Test", "Not shown");
        assert!(can_write(&io::stderr()), "the test runner reads stderr");
    }

    #[test]
    fn without_a_readable_stderr_a_message_box_shows_the_error() {
        thread_local! {
            static SHOWN: RefCell<Vec<(u16, u16, MESSAGEBOX_STYLE)>> =
                const { RefCell::new(Vec::new()) };
        }
        unsafe extern "system" fn record(
            owner: HWND,
            message: PCWSTR,
            title: PCWSTR,
            style: MESSAGEBOX_STYLE,
        ) -> MESSAGEBOX_RESULT {
            assert!(owner.is_null(), "message box has no owner window");
            // SAFETY: `show_unless` passes valid, non-null, aligned NUL-terminated
            // UTF-16 pointers that remain live for the duration of this call.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let first = unsafe { (*title, *message, style) };
            SHOWN.with_borrow_mut(|shown| shown.push(first));
            0
        }
        SHOWN.with_borrow_mut(Vec::clear);
        show_unless(true, "Title", "Printed", record);
        show_unless(false, "Title", "Message", record);
        let style = MB_OK | MB_ICONERROR | MB_SETFOREGROUND;
        assert_eq!(SHOWN.take(), [(u16::from(b'T'), u16::from(b'M'), style)]);
    }

    #[test]
    fn text_for_windows_ends_in_nul() {
        assert_eq!(wide("a\u{2019}"), [0x61, 0x2019, 0]);
    }
}
