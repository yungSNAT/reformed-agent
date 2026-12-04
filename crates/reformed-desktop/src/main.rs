//! Argument parsing and window start-up; the window itself is in `ui`.

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use eframe::egui;
use reformed_desktop::{fonts, instance, ui};

#[derive(Parser)]
#[command(name = "reformed-desktop", version, about = "Reformed Agent Desktop")]
struct Cli {
    /// Draw one frame, report the graphics back end on stderr, then exit.
    #[arg(long)]
    exit_after_first_frame: bool,
}

struct DesktopApp {
    state: ui::AppState,
    exit_after_first_frame: bool,
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        ui::show(ui, &mut self.state);
        // Every test start-up exits here, so no line may run only when it does not.
        self.exit_after_first_frame
            .then(|| report_and_close(ui.ctx(), frame));
    }
}

fn report_and_close(ctx: &egui::Context, frame: &eframe::Frame) {
    if let Some(render) = frame.wgpu_render_state() {
        let adapter = render.adapter.get_info();
        eprintln!("wgpu back end: {:?} ({})", adapter.backend, adapter.name);
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
        ..Default::default()
    };
    let result = eframe::run_native(
        ui::TITLE,
        options,
        Box::new(move |creation| {
            Ok(Box::new(DesktopApp {
                state: ui::setup(&creation.egui_ctx, fonts),
                exit_after_first_frame: cli.exit_after_first_frame,
            }))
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
