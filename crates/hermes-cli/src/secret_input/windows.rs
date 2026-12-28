use winsafe::{co, prelude::*, HSTD};

/// Hides typing at a console and returns what shows it again, or `None` when
/// standard input is not a console.
pub(super) fn hide_typing() -> Option<impl FnOnce()> {
    // Dropping the guard would close standard input, so `leak` takes the handle out.
    let input = HSTD::GetStdHandle(co::STD_HANDLE::INPUT).ok()?.leak();
    let shown = input.GetConsoleMode().ok()?;
    input
        .SetConsoleMode(shown & !co::CONSOLE::ENABLE_ECHO_INPUT)
        .ok()?;
    Some(move || {
        let _ = input.SetConsoleMode(shown);
    })
}
