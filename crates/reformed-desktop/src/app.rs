//! The eframe application: the screens in [`ui`], and the `--exit-after-first-frame`
//! hook used by start-up smoke tests.

use eframe::egui;

use crate::ui;

pub struct DesktopApp {
    state: ui::AppState,
    exit_after_first_frame: bool,
    reported: bool,
}

impl DesktopApp {
    pub fn new(state: ui::AppState, exit_after_first_frame: bool) -> Self {
        Self {
            state,
            exit_after_first_frame,
            reported: false,
        }
    }
}

impl eframe::App for DesktopApp {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        ui::show(ui, &mut self.state);
        if self.exit_after_first_frame {
            // The window may draw again, or the pass be repeated, before the
            // close takes effect: ask every time, report once.
            if !std::mem::replace(&mut self.reported, true) {
                report_back_end(frame);
            }
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn report_back_end(frame: &eframe::Frame) {
    if let Some(render) = frame.wgpu_render_state() {
        let adapter = render.adapter.get_info();
        eprintln!("wgpu back end: {:?} ({})", adapter.backend, adapter.name);
    }
}
