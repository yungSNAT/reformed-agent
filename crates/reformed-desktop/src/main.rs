//! Argument parsing and window start-up; the window itself is in `ui`.

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use eframe::egui;
use reformed_desktop::app::DesktopApp;
use reformed_desktop::{fonts, instance, ui};

#[derive(Parser)]
#[command(name = "reformed-desktop", version, about = "Reformed Agent Desktop")]
struct Cli {
    /// Draw one frame, report the graphics back end on stderr, then exit.
    #[arg(long, hide = true)]
    exit_after_first_frame: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Before anything writes to the home; see check_implicit_home for the limit.
    if let Err(refusal) = hermes_config::check_implicit_home() {
        eprintln!("{refusal}");
        return ExitCode::FAILURE;
    }
    // The agent's own resolution: HERMES_HOME, HERMES_AGENT_ULTRA_HOME, then
    // ~/.hermes-agent-ultra.
    let _lock = match instance::acquire(&hermes_config::hermes_home()) {
        Ok(lock) => lock,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let fonts = fonts::system_ui_fonts();
    if fonts.is_none() {
        eprintln!("{}", fonts::NO_FONT_MESSAGE);
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(ui::TITLE)
            .with_inner_size([720.0, 480.0])
            .with_min_inner_size([360.0, 240.0])
            // No icon of our own yet; an empty one keeps the toolkit's off the window.
            .with_icon(Arc::new(egui::IconData::default())),
        // winit prefers Wayland whenever WAYLAND_DISPLAY is set, and a
        // dependency links the Wayland back end in; this app runs on X11
        // (XWayland on a Wayland desktop) until native Wayland is tested.
        #[cfg(target_os = "linux")]
        event_loop_builder: Some(Box::new(|builder| {
            use winit::platform::x11::EventLoopBuilderExtX11;
            builder.with_x11();
        })),
        ..Default::default()
    };
    let result = eframe::run_native(
        ui::TITLE,
        options,
        Box::new(move |creation| {
            Ok(Box::new(DesktopApp::new(
                ui::setup(&creation.egui_ctx, fonts),
                cli.exit_after_first_frame,
            )))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Couldn't open the window: {err}");
            ExitCode::FAILURE
        }
    }
}
