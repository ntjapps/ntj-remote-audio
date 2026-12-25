//! The window. It only shows and starts jobs: all work is done in threads of [`Session`], also when the window hangs.

use eframe::egui::{self, Align, Align2, Color32, CornerRadius, Layout, RichText, Stroke, Vec2, ViewportCommand};
use remote_audio::session::{self, Job, Mood, Output, Role, Session, Sound, Status};
use remote_audio::settings::Settings;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

const REPAINT: Duration = Duration::from_millis(100);
const LIST_EVERY: Duration = Duration::from_secs(3);

const GOOD: Color32 = Color32::from_rgb(22, 110, 58);
const ATTENTION: Color32 = Color32::from_rgb(140, 88, 0);
const BAD: Color32 = Color32::from_rgb(176, 28, 28);
const NEUTRAL: Color32 = Color32::from_rgb(60, 64, 72);

/// The running job. It lives outside the window, so that the sound goes on when the window fails.
pub type Running = Arc<Mutex<Option<Session>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// Another copy runs: this one only says so.
    AlreadyOpen,
    /// Closes by itself after this time and starts nothing.
    Test(Duration),
}

/// Shows the window until it is closed. Returns what drew it and what did not work before. An error means that nothing did.
pub fn show(running: &Running, log: &str, notes: &[String], mode: Mode) -> Result<String, String> {
    let mut problems = Vec::new();
    // Windows without a graphics driver, also over remote desktop, has no usable OpenGL, but always Direct3D.
    #[cfg(windows)]
    let renderers = [eframe::Renderer::Glow, eframe::Renderer::Wgpu];
    #[cfg(not(windows))]
    let renderers = [eframe::Renderer::Glow];
    for renderer in renderers {
        let drawn = Arc::new(AtomicBool::new(false));
        let options = eframe::NativeOptions {
            renderer,
            viewport: egui::ViewportBuilder::default()
                .with_title("NTJ Remote Audio")
                .with_inner_size([560.0, 640.0])
                .with_min_inner_size([420.0, 420.0])
                .with_drag_and_drop(false)
                .with_icon(icon()),
            ..Default::default()
        };
        let create = {
            let (running, drawn, log, notes) = (running.clone(), drawn.clone(), log.to_owned(), notes.to_vec());
            move |context: &eframe::CreationContext<'_>| -> Result<Box<dyn eframe::App>, _> {
                context.egui_ctx.set_theme(egui::Theme::Dark);
                // The standard grey is hard to read from a distance.
                context.egui_ctx.all_styles_mut(|style| {
                    style.visuals.override_text_color = Some(Color32::from_gray(225));
                });
                context.egui_ctx.set_zoom_factor(1.15);
                Ok(Box::new(Window::new(running, drawn, log, notes, mode)))
            }
        };
        let run = || eframe::run_native("ntj-remote-audio", options, Box::new(create));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        let problem = match result {
            Ok(Ok(())) if drawn.load(Ordering::Relaxed) => {
                problems.insert(0, format!("{renderer:?} works"));
                return Ok(problems.join("; "));
            }
            Ok(Ok(())) => "nothing was drawn".to_owned(),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the window has a fault".to_owned(),
        };
        problems.push(format!("{renderer:?}: {problem}"));
    }
    Err(problems.join("; "))
}

type Outputs = Result<Vec<Output>, String>;

struct Window {
    running: Running,
    drawn: Arc<AtomicBool>,
    log: String,
    notes: Vec<String>,
    mode: Mode,
    opened: Instant,
    settings: Settings,
    /// Uses no sound devices.
    test: bool,
    outputs: Outputs,
    /// Addresses of this PC.
    addresses: Vec<IpAddr>,
    lists: mpsc::Receiver<(Outputs, Vec<IpAddr>)>,
    /// Asks for a new list. Closed when the window ends, which ends the thread too.
    list: mpsc::Sender<()>,
    listed: Instant,
    problem: Option<String>,
    ask_to_close: bool,
    may_close: bool,
}

impl Window {
    fn new(running: Running, drawn: Arc<AtomicBool>, log: String, notes: Vec<String>, mode: Mode) -> Self {
        let (list, asked) = mpsc::channel();
        let (tell, lists) = mpsc::channel();
        // A driver may take long to answer, and Windows wants another kind of thread for this than for a window.
        let spawned = std::thread::Builder::new().name("list".into()).spawn(move || {
            while asked.recv().is_ok() {
                let outputs = session::outputs().map_err(|error| error.to_string());
                if tell.send((outputs, session::own_addresses())).is_err() {
                    break;
                }
            }
        });
        let window = Self {
            running,
            drawn,
            log,
            notes,
            mode,
            opened: Instant::now(),
            settings: Settings::load(),
            test: false,
            outputs: Ok(Vec::new()),
            addresses: Vec::new(),
            lists,
            list,
            listed: Instant::now(),
            problem: spawned.err().map(|error| error.to_string()),
            ask_to_close: false,
            may_close: false,
        };
        let _ = window.list.send(());
        window
    }

    fn with_session<T>(&self, work: impl FnOnce(&mut Option<Session>) -> T) -> T {
        work(&mut self.running.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn start(&mut self) {
        let Some(job) = self.settings.job(self.test) else { return };
        // A test does not start by itself the next time.
        self.save(!self.test);
        self.start_job(job);
    }

    fn start_job(&self, job: Job) {
        self.with_session(|session| *session = Some(Session::start(job, Some(self.log.clone()))));
    }

    fn save(&mut self, running: bool) {
        self.settings.running = running;
        self.problem = self.settings.save().err().map(|error| format!("The settings could not be saved: {error}"));
    }

    fn refresh(&mut self) {
        if let Some(lists) = self.lists.try_iter().last() {
            (self.outputs, self.addresses) = lists;
        }
        if self.listed.elapsed() > LIST_EVERY {
            self.listed = Instant::now();
            let _ = self.list.send(());
        }
    }

    fn choices(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.label(RichText::new("What does this PC do?").size(18.0).strong());
        ui.add_space(4.0);
        ui.columns(2, |columns| {
            for (column, sends, title, text) in [
                (0, false, "Play sound", "The PC at the mixer.\nStart this one first."),
                (1, true, "Send sound", "The PC with ProPresenter.\nThen start this one."),
            ] {
                let chosen = self.settings.sends == Some(sends);
                let mut all = egui::text::LayoutJob::default();
                let color = columns[column].visuals().strong_text_color();
                all.append(title, 0.0, egui::TextFormat::simple(egui::FontId::proportional(19.0), color));
                let small = egui::FontId::proportional(13.0);
                all.append(&format!("\n{text}"), 0.0, egui::TextFormat::simple(small, color));
                let mut button = egui::Button::new(all).min_size(Vec2::new(columns[column].available_width(), 78.0));
                if chosen {
                    button = button.fill(Color32::from_rgb(28, 84, 140));
                }
                if columns[column].add(button).clicked() {
                    self.settings.sends = Some(sends);
                }
            }
        });
        let Some(sends) = self.settings.sends else { return };
        ui.add_space(12.0);
        if !self.test {
            self.choose_output(ui, if sends { "ProPresenter plays to" } else { "Output to the mixer" });
        }
        if sends {
            ui.add_space(8.0);
            let label = ui.label("Address that the sound PC shows");
            let field = egui::TextEdit::singleline(&mut self.settings.address)
                .hint_text("for example 192.0.2.10")
                .font(egui::FontId::proportional(18.0))
                .desired_width(f32::INFINITY);
            ui.add(field).labelled_by(label.id);
        }
        ui.add_space(12.0);
        let ready = !sends || !self.settings.address.trim().is_empty();
        let start = wide_button(RichText::new("Start").size(20.0).strong().color(Color32::WHITE), 44.0);
        let start = start.fill(GOOD);
        if in_full_width(ui, ready, start).on_disabled_hover_text("Type the address first").clicked() {
            self.start();
        }
        ui.add_space(8.0);
        ui.collapsing("Tests", |ui| {
            ui.checkbox(&mut self.test, "Test the network without sound devices (set this on both PCs)");
            if ui.button("Measure this sound output (1 minute, plays only silence)").clicked() {
                let output = self.settings.output.clone();
                self.start_job(Job::Check(output.map_or(Sound::Standard, Sound::Output)));
            }
        });
    }

    fn choose_output(&mut self, ui: &mut egui::Ui, question: &str) {
        ui.label(question);
        let standard = "Standard output of Windows";
        let connected = |output: &Output| self.outputs.as_ref().is_ok_and(|all| all.iter().any(|o| o.id == output.id));
        let shown = match &self.settings.output {
            None => standard.to_owned(),
            Some(output) if connected(output) => output.name.clone(),
            Some(output) => format!("{} (not connected)", output.name),
        };
        let mut chosen = self.settings.output.clone();
        egui::ComboBox::from_id_salt("output").width(ui.available_width()).selected_text(shown).show_ui(ui, |ui| {
            ui.selectable_value(&mut chosen, None, standard);
            for output in self.outputs.iter().flatten() {
                ui.selectable_value(&mut chosen, Some(output.clone()), &output.name);
            }
        });
        self.settings.output = chosen;
        if let Err(error) = &self.outputs {
            ui.colored_label(ui.visuals().warn_fg_color, format!("Cannot list the sound outputs: {error}"));
        }
    }

    fn show_job(&mut self, ui: &mut egui::Ui, status: &Status, stopping: bool, finished: bool) {
        let (mood, text) =
            if stopping && !finished { (Mood::Attention, "Stopping".to_owned()) } else { status.state(Instant::now()) };
        let color = match mood {
            Mood::Good => GOOD,
            Mood::Attention if status.link.is_none() => NEUTRAL,
            Mood::Attention => ATTENTION,
            Mood::Bad => BAD,
        };
        let title = match status.role {
            Role::Play => "This PC plays sound",
            Role::Send => "This PC sends sound",
            Role::Check => "Sound check",
        };
        ui.label(RichText::new(title).size(15.0));
        ui.add_space(4.0);
        egui::Frame::new().fill(color).corner_radius(CornerRadius::same(8)).inner_margin(16.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(56.0);
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.label(RichText::new(text).size(23.0).strong().color(Color32::WHITE));
            });
        });
        if status.role != Role::Check {
            ui.add_space(8.0);
            // An old level would look like sound.
            let lives = status.ended.is_none() && status.updated.elapsed() < Duration::from_secs(1);
            meter(ui, if lives { status.peak } else { 0.0 });
            ui.add_space(8.0);
            match &status.last_dropout {
                None => ui.label("No dropouts since the start"),
                Some((time, _, text)) => {
                    let count =
                        if status.dropouts == 1 { "1 dropout" } else { &format!("{} dropouts", status.dropouts) };
                    ui.colored_label(ui.visuals().warn_fg_color, format!("{count}. Last at {time}: {text}"))
                }
            };
        }
        if status.role == Role::Play && !finished {
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("Address for the other PC:");
                for address in &self.addresses {
                    ui.label(RichText::new(address.to_string()).size(22.0).strong().monospace());
                }
                if self.addresses.is_empty() {
                    ui.label("not found. The command ipconfig shows it");
                }
            });
            if self.addresses.len() > 1 {
                ui.label(RichText::new("Use the address of the cable to the other PC.").size(13.0));
            }
        }
        ui.add_space(12.0);
        let text = if finished { "Back" } else { "Stop" };
        let button = wide_button(RichText::new(text).size(18.0), 38.0);
        // An identity of its own: it must not inherit the keyboard from Start.
        let clicked = ui.push_id("stop", |ui| in_full_width(ui, finished || !stopping, button).clicked()).inner;
        if clicked {
            // After a failure it still starts by itself the next time.
            if status.role != Role::Check && !finished {
                self.save(false);
            }
            self.with_session(|session| {
                if finished {
                    *session = None;
                } else if let Some(session) = session {
                    session.stop();
                }
            });
        }
        ui.add_space(8.0);
        let open = status.role == Role::Check;
        egui::CollapsingHeader::new("Details").default_open(open).show(ui, |ui| {
            if !status.details.is_empty() {
                ui.label(&status.details);
            }
            ui.label("Messages, also in this file:");
            ui.horizontal_wrapped(|ui| {
                ui.monospace(&self.log);
                if ui.small_button("Copy path").clicked() {
                    ui.ctx().copy_text(self.log.clone());
                }
            });
            egui::ScrollArea::both().max_height(220.0).auto_shrink([false, true]).stick_to_bottom(true).show(
                ui,
                |ui| {
                    for line in &status.lines {
                        ui.add(egui::Label::new(RichText::new(line).monospace().size(11.5)).extend());
                    }
                },
            );
        });
    }

    fn close_question(&mut self, context: &egui::Context) {
        egui::Modal::new(egui::Id::unique("close")).show(context, |ui| {
            ui.set_max_width(320.0);
            ui.label(RichText::new("Stop the sound?").size(20.0).strong());
            ui.add_space(6.0);
            ui.label("The sound stops when this program closes.");
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Keep running").size(16.0).strong()).clicked() {
                    self.ask_to_close = false;
                }
                if ui.button(RichText::new("Stop and close").size(16.0)).clicked() {
                    self.may_close = true;
                    context.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
    }
}

impl eframe::App for Window {
    /// Also runs while the window is hidden.
    fn logic(&mut self, context: &egui::Context, _: &mut eframe::Frame) {
        context.request_repaint_after(REPAINT);
        if matches!(self.mode, Mode::Test(time) if self.opened.elapsed() >= time) {
            self.may_close = true;
            context.send_viewport_cmd(ViewportCommand::Close);
        }
        let works = self.with_session(|session| session.as_ref().is_some_and(|session| !session.is_finished()));
        if works && !self.may_close && context.input(|input| input.viewport().close_requested()) {
            context.send_viewport_cmd(ViewportCommand::CancelClose);
            context.send_viewport_cmd(ViewportCommand::Minimized(false));
            context.send_viewport_cmd(ViewportCommand::Focus);
            self.ask_to_close = true;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        self.drawn.store(true, Ordering::Relaxed);
        self.refresh();
        let shown = self.with_session(|session| {
            session.as_ref().map(|session| (session.status(), session.is_stopping(), session.is_finished()))
        });
        // The user stopped it: nothing more to show.
        let shown = match shown {
            Some((_, true, true)) => {
                self.with_session(|session| *session = None);
                None
            }
            shown => shown,
        };
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for note in self.notes.iter().chain(&self.problem) {
                    ui.colored_label(ui.visuals().warn_fg_color, note);
                }
                if self.mode == Mode::AlreadyOpen {
                    ui.add_space(12.0);
                    ui.label(RichText::new("This program is open already.").size(22.0).strong());
                    ui.label("Look for it in the taskbar. You can close this window.");
                    return;
                }
                match &shown {
                    Some((status, stopping, finished)) => self.show_job(ui, status, *stopping, *finished),
                    None => self.choices(ui),
                }
            });
        });
        if self.ask_to_close {
            self.close_question(ui.ctx());
        }
    }
}

fn wide_button(text: RichText, height: f32) -> egui::Button<'static> {
    egui::Button::new(text).min_size(Vec2::new(0.0, height))
}

/// Adds a button over the whole width, with its text in the middle.
fn in_full_width(ui: &mut egui::Ui, enabled: bool, button: egui::Button<'_>) -> egui::Response {
    ui.vertical_centered_justified(|ui| ui.add_enabled(enabled, button)).inner
}

/// Level from -60 dB to full scale.
fn meter(ui: &mut egui::Ui, peak: f32) {
    let decibels = 20.0 * peak.max(0.000_001).log10();
    let part = ((decibels + 60.0) / 60.0).clamp(0.0, 1.0);
    let (area, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(area, 4.0, Color32::from_gray(28));
    let mut full = area;
    full.set_width(area.width() * part);
    let color = if decibels > -1.0 { BAD } else { Color32::from_rgb(52, 168, 83) };
    painter.rect_filled(full, 4.0, color);
    painter.rect_stroke(area, 4.0, Stroke::new(1.0, Color32::from_gray(90)), egui::StrokeKind::Inside);
    let text = if part > 0.0 { format!("{decibels:.0} dB") } else { "no level".to_owned() };
    painter.text(area.center(), Align2::CENTER_CENTER, &text, egui::FontId::proportional(13.0), Color32::WHITE);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, &text));
}

/// Four bars, like a level meter.
fn icon() -> egui::IconData {
    const SIZE: usize = 64;
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let height = [22, 44, 34, 14][x / 16];
            let bar = (4..12).contains(&(x % 16)) && (8..56).contains(&y) && 56 - y <= height;
            rgba.extend(if bar { [90, 214, 120, 255] } else { [24, 40, 56, 255] });
        }
    }
    egui::IconData { rgba, width: SIZE as u32, height: SIZE as u32 }
}
