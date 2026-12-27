#![windows_subsystem = "windows"] // no console behind the window

use std::io;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui::{self, Button, Color32, RichText, Slider, Ui};
use memorychecker::disk::{self, Info, RawDisk};
use memorychecker::probe::{self, Params, SLOT};
use memorychecker::{Outcome, Step, gb};

enum Message {
    Step(Step),
    Done(io::Result<Outcome>),
}

enum Screen {
    Setup,
    Confirm { disk: RawDisk, drive: Info, contents: Vec<String> },
    Running { messages: Receiver<Message>, step: Step },
    Done(io::Result<Outcome>),
}

struct App {
    drives: Vec<Info>,
    selected: usize,
    iterations: u64,
    replug: bool,
    error: String,
    screen: Screen,
}

fn testable_drives() -> Vec<Info> {
    disk::list().into_iter().filter(|d| d.external).collect()
}

fn name(drive: &Info) -> String {
    format!("{}, {} (disk {})", drive.model, gb(drive.size), drive.number)
}

fn bad_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(255, 120, 110) } else { Color32::from_rgb(176, 24, 24) }
}

fn good_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode { Color32::from_rgb(110, 220, 130) } else { Color32::from_rgb(0, 110, 45) }
}

impl App {
    fn params(&self) -> Params {
        Params { samples: self.iterations, ..Default::default() }
    }

    fn setup(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading("Drive to test");
            if ui.button("Refresh").clicked() {
                self.drives = testable_drives();
                self.selected = 0;
            }
        });
        for (i, drive) in self.drives.iter().enumerate() {
            ui.radio_value(&mut self.selected, i, name(drive));
        }
        let Some(drive) = self.drives.get(self.selected) else {
            ui.label("No USB drive or memory card found. Plug one in, then press Refresh.\nInternal drives cannot be tested.");
            return;
        };

        ui.add_space(16.0);
        let label = ui.heading("Iterations");
        ui.spacing_mut().slider_width = 300.0;
        ui.add(Slider::new(&mut self.iterations, 1..=(drive.size / SLOT).max(1)).logarithmic(true)).labelled_by(label.id);
        let (bytes, share) = probe::cost(drive.size, &self.params());
        ui.label(format!(
            "Drag the slider, or click the number to type one. Each iteration tests one random block. This writes about {} and, if every block passes, proves at least {:.2}% of the drive real.",
            gb(bytes),
            share * 100.0
        ));

        ui.add_space(16.0);
        ui.checkbox(&mut self.replug, "Pause for me to unplug the drive, to prove the data survives without power");

        ui.add_space(16.0);
        if ui.button("Test this drive...").clicked() {
            let opened = RawDisk::open(drive.number).and_then(|disk| disk.info().map(|drive| (disk, drive)));
            match opened {
                Ok((disk, drive)) => {
                    self.error.clear();
                    self.screen = Screen::Confirm { disk, contents: disk::contents(drive.number), drive };
                }
                Err(e) => self.error = format!("Cannot test this drive: {e}."),
            }
        }
        if !self.error.is_empty() {
            ui.colored_label(bad_color(ui), &self.error);
        }
    }

    /// Shows the question; returns the answer once there is one.
    fn confirm(ui: &Ui, drive: &Info, contents: &[String]) -> Option<bool> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("confirm")).show(ui.ctx(), |ui| {
            ui.set_max_width(400.0);
            ui.heading("Erase this drive?");
            ui.label(RichText::new(name(drive)).strong());
            for line in contents {
                ui.label(line);
            }
            ui.add_space(8.0);
            ui.colored_label(bad_color(ui), "Everything on it will be permanently lost, and its partitions removed.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
                let erase = Button::new(RichText::new("Erase and test").color(Color32::WHITE)).fill(Color32::from_rgb(176, 24, 24));
                if ui.add(erase).clicked() {
                    answer = Some(true);
                }
            });
        });
        if modal.should_close() { Some(false) } else { answer }
    }

    fn start(&self, disk: RawDisk, drive: Info, ctx: egui::Context) -> Screen {
        let (send, messages) = mpsc::channel();
        let (params, replug) = (self.params(), self.replug);
        thread::spawn(move || {
            // Sending fails only when the window is gone, and then nobody needs the message.
            let tell = |message| {
                let _ = send.send(message);
                ctx.request_repaint();
            };
            let result = memorychecker::test(disk, &drive, &params, replug, |step| tell(Message::Step(step)));
            tell(Message::Done(result));
        });
        Screen::Running { messages, step: Step::Progress("Writing", 0) }
    }

    fn ui(&mut self, ui: &mut Ui) {
        match std::mem::replace(&mut self.screen, Screen::Setup) {
            Screen::Setup => self.setup(ui),
            Screen::Confirm { disk, drive, contents } => {
                self.setup(ui); // stays visible behind the question, which blocks clicks on it
                let answer = Self::confirm(ui, &drive, &contents);
                self.screen = match answer {
                    Some(true) => self.start(disk, drive, ui.ctx().clone()),
                    Some(false) => Screen::Setup,
                    None => Screen::Confirm { disk, drive, contents },
                };
            }
            Screen::Running { messages, mut step } => {
                let result = loop {
                    match messages.try_recv() {
                        Ok(Message::Step(new)) => step = new,
                        Ok(Message::Done(result)) => break Some(result),
                        Err(TryRecvError::Empty) => break None,
                        Err(TryRecvError::Disconnected) => break Some(Err(io::Error::other("the test stopped unexpectedly"))),
                    }
                };
                match &step {
                    Step::Progress(stage, percent) => {
                        ui.heading(*stage);
                        ui.add(egui::ProgressBar::new(*percent as f32 / 100.0).show_percentage());
                        ui.label("Keep the drive plugged in.");
                    }
                    Step::Unplug => {
                        ui.heading("Unplug the drive now");
                        ui.label("Wait 10 seconds, then plug it back in. The test continues by itself.\nIf Windows offers to format the drive, choose Cancel.");
                        ui.spinner();
                    }
                }
                ui.label("To stop, close this window. The drive is already erased.");
                self.screen = match result {
                    Some(result) => Screen::Done(result),
                    None => Screen::Running { messages, step },
                };
            }
            Screen::Done(result) => {
                match &result {
                    Ok(outcome) => {
                        let color = if outcome.genuine { good_color(ui) } else { bad_color(ui) };
                        ui.label(RichText::new(outcome.title).size(32.0).strong().color(color));
                        ui.label(&outcome.details);
                        ui.add_space(8.0);
                        ui.label("Create a new partition in Disk Management before using the drive again.");
                    }
                    Err(e) => {
                        ui.heading("No result");
                        ui.colored_label(bad_color(ui), format!("The test did not finish: {e}."));
                    }
                }
                ui.add_space(16.0);
                if ui.button("Test another drive").clicked() {
                    self.drives = testable_drives();
                    self.selected = 0;
                } else {
                    self.screen = Screen::Done(result);
                }
            }
        }
    }
}

fn main() -> eframe::Result {
    let mut app = App {
        drives: testable_drives(),
        selected: 0,
        iterations: Params::default().samples,
        replug: false,
        error: String::new(),
        screen: Screen::Setup,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([700.0, 480.0]),
        ..Default::default()
    };
    // shortcut: needs OpenGL and closes silently without it, switch to the wgpu renderer if that comes up
    eframe::run_ui_native("MemoryChecker", options, move |ui, _| {
        if ui.ctx().cumulative_frame_nr() == 0 {
            ui.ctx().set_zoom_factor(1.25); // the default text is small; Ctrl +/- still changes it
        }
        egui::CentralPanel::default().show(ui, |ui| app.ui(ui));
    })
}
