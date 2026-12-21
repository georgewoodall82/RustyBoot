//! The installer window (iced).
//!
//! The window itself never runs privileged: installing re-launches this
//! executable through `pkexec` in `--worker` mode and reads its progress.

use crate::drives::{self, Drive};
use crate::install::STEPS;
use crate::platform;
use iced::border::Radius;
use iced::font::{Family, Weight};
use iced::futures::channel::mpsc;
use iced::widget::{button, column, container, opaque, progress_bar, row, scrollable, space, stack, svg, text, text_input};
use iced::{window, Border, Color, Element, Font, Length, Padding, Size, Subscription, Task, Theme};
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::Duration;

// ---- palette ---------------------------------------------------------------
const BG: Color = Color::from_rgb(0.051, 0.055, 0.063);
const PANEL: Color = Color::from_rgb(0.078, 0.082, 0.094);
const FIELD: Color = Color::from_rgb(0.059, 0.063, 0.071);
const RAISED: Color = Color::from_rgb(0.110, 0.118, 0.133);
const BORDER: Color = Color::from_rgb(0.145, 0.157, 0.176);
const BORDER2: Color = Color::from_rgb(0.212, 0.227, 0.255);
const TEXT: Color = Color::from_rgb(0.925, 0.929, 0.937);
const TEXT2: Color = Color::from_rgb(0.643, 0.663, 0.694);
const TEXT3: Color = Color::from_rgb(0.427, 0.447, 0.482);
const ACCENT: Color = Color::from_rgb(0.910, 0.404, 0.173);
const DANGER: Color = Color::from_rgb(0.898, 0.325, 0.294);
const OK: Color = Color::from_rgb(0.298, 0.686, 0.478);

const SANS: Font = Font { family: Family::Name("Adwaita Sans"), ..Font::DEFAULT };
const BOLD: Font = Font { family: Family::Name("Adwaita Sans"), weight: Weight::Semibold, ..Font::DEFAULT };
const MONO: Font = Font { family: Family::Name("Adwaita Mono"), ..Font::DEFAULT };

fn alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

pub fn run() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("RustyBoot")
        .theme(App::theme)
        .subscription(App::subscription)
        .font(include_bytes!("../../../assets/fonts/Sans-400.ttf").as_slice())
        .font(include_bytes!("../../../assets/fonts/Sans-600.ttf").as_slice())
        .font(include_bytes!("../../../assets/fonts/Mono-400.ttf").as_slice())
        .default_font(SANS)
        .antialiasing(true)
        .window(window::Settings { size: Size::new(1000.0, 720.0), min_size: Some(Size::new(820.0, 600.0)), position: window::Position::Centered, ..Default::default() })
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Install,
    Update,
}

enum Screen {
    Pick,
    Confirm(Action),
    Working { action: Action, drive: Drive, step: Option<usize>, text: String },
    Done { action: Action, drive: Drive },
    Failed(String),
}

struct App {
    drives: Vec<Drive>,
    selected: Option<String>,
    show_all: bool,
    label: String,
    esp_mib: u64,
    screen: Screen,
    usb_icon: svg::Handle,
    usb_icon_hi: svg::Handle,
    /// Dev aid: RUSTYBOOT_SHOT=path.ppm saves a screenshot and exits.
    shot: Option<String>,
}

#[derive(Debug, Clone)]
enum Msg {
    Tick,
    Drives(Vec<Drive>),
    Select(String),
    ShowAll(bool),
    Label(String),
    Esp(u64),
    Ask(Action),
    Cancel,
    Confirm,
    Line(String),
    Exit(Option<i32>),
    Back,
    OpenDrive(String),
    ShotNow,
    Shot(window::Screenshot),
}

fn usb_svg(stroke: &str) -> svg::Handle {
    let s = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="{stroke}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><rect x="7.5" y="9" width="9" height="13" rx="2.2"/><path d="M9.5 9V3h5v6"/><path d="M11 5.8h.01M13 5.8h.01"/></svg>"##
    );
    svg::Handle::from_memory(s.into_bytes())
}

impl App {
    fn boot() -> (Self, Task<Msg>) {
        let app = App {
            drives: Vec::new(),
            selected: None,
            show_all: false,
            label: rb_core::DATA_LABEL.to_string(),
            esp_mib: 64,
            screen: Screen::Pick,
            usb_icon: usb_svg("#A4A9B1"),
            usb_icon_hi: usb_svg("#E8672C"),
            shot: std::env::var("RUSTYBOOT_SHOT").ok(),
        };
        let t = app.refresh();
        (app, t)
    }

    fn theme(&self) -> Theme {
        Theme::custom(
            "RustyBoot",
            iced::theme::Palette { background: BG, text: TEXT, primary: ACCENT, success: OK, warning: Color::from_rgb(0.9, 0.64, 0.23), danger: DANGER },
        )
    }

    fn refresh(&self) -> Task<Msg> {
        let all = self.show_all;
        Task::perform(async move { drives::list(all) }, Msg::Drives)
    }

    fn subscription(&self) -> Subscription<Msg> {
        if matches!(self.screen, Screen::Pick | Screen::Done { .. }) {
            iced::time::every(Duration::from_secs(2)).map(|_| Msg::Tick)
        } else {
            Subscription::none()
        }
    }

    fn selected_drive(&self) -> Option<&Drive> {
        self.selected.as_ref().and_then(|p| self.drives.iter().find(|d| &d.path == p))
    }

    fn update(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::Tick => return self.refresh(),
            Msg::Drives(mut list) => {
                if std::env::var("RUSTYBOOT_FAKE").is_ok() {
                    list = fake_drives();
                    if let Ok(p) = std::env::var("RUSTYBOOT_PREVIEW") {
                        if self.selected.is_none() {
                            self.selected = Some(list[0].path.clone());
                            let d = list[0].clone();
                            self.screen = match p.as_str() {
                                "confirm" => Screen::Confirm(Action::Install),
                                "working" => Screen::Working { action: Action::Install, drive: d, step: Some(2), text: String::new() },
                                "done" => Screen::Done { action: Action::Install, drive: d },
                                "failed" => Screen::Failed("couldn't open /dev/sdb for writing: Device or resource busy".into()),
                                _ => Screen::Pick,
                            };
                            if p == "select" { self.selected = Some(list[1].path.clone()); }
                        }
                    }
                }
                self.drives = list;
                if self.shot.take().is_some() {
                    return Task::perform(async { std::thread::sleep(Duration::from_millis(1200)) }, |_| Msg::ShotNow);
                }
                if self.selected_drive().is_none_or(|d| d.system) {
                    self.selected = None;
                }
            }
            Msg::Select(p) => self.selected = Some(p),
            Msg::ShowAll(v) => {
                self.show_all = v;
                return self.refresh();
            }
            Msg::Label(l) => self.label = l.chars().take(11).collect(),
            Msg::Esp(m) => self.esp_mib = m,
            Msg::Ask(a) => {
                if self.selected_drive().is_some() {
                    self.screen = Screen::Confirm(a);
                }
            }
            Msg::Cancel | Msg::Back => self.screen = Screen::Pick,
            Msg::Confirm => {
                let Screen::Confirm(action) = self.screen else { return Task::none() };
                let Some(drive) = self.selected_drive().cloned() else { return Task::none() };
                let label = if self.label.trim().is_empty() { rb_core::DATA_LABEL.to_string() } else { self.label.trim().to_string() };
                let esp = self.esp_mib;
                self.screen = Screen::Working { action, drive: drive.clone(), step: None, text: "Waiting for permission…".into() };
                return Task::stream(iced::stream::channel(512, move |tx: mpsc::Sender<Msg>| async move {
                    spawn_worker(tx, action, &drive.path, &label, esp);
                }));
            }
            Msg::Line(l) => {
                if let Screen::Working { step, text, .. } = &mut self.screen {
                    if let Some(rest) = l.strip_prefix("STEP ") {
                        let (n, t) = rest.split_once(' ').unwrap_or((rest, ""));
                        *step = n.parse().ok();
                        *text = t.to_string();
                    } else if let Some(e) = l.strip_prefix("ERROR ") {
                        self.screen = Screen::Failed(e.to_string());
                    }
                }
            }
            Msg::Exit(code) => {
                if let Screen::Working { action, drive, .. } = &self.screen {
                    self.screen = if code == Some(0) {
                        Screen::Done { action: *action, drive: drive.clone() }
                    } else if platform::permission_denied(code) {
                        Screen::Failed("Permission was not granted, so nothing was changed.".into())
                    } else {
                        Screen::Failed("The installer stopped unexpectedly.".into())
                    };
                }
            }
            Msg::ShotNow => return window::latest().and_then(window::screenshot).map(Msg::Shot),
            Msg::Shot(shot) => {
                if let Ok(path) = std::env::var("RUSTYBOOT_SHOT") {
                    let (w, h) = (shot.size.width as usize, shot.size.height as usize);
                    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
                    for px in shot.rgba.chunks_exact(4) {
                        out.extend_from_slice(&px[..3]);
                    }
                    let _ = std::fs::write(path, out);
                }
                return iced::exit();
            }
            Msg::OpenDrive(p) => {
                platform::open_folder(&p);
            }
        }
        Task::none()
    }

    // ---- views -------------------------------------------------------------

    fn view(&self) -> Element<'_, Msg> {
        let body: Element<Msg> = match &self.screen {
            Screen::Pick | Screen::Confirm(_) => self.pick_view(),
            Screen::Working { action, drive, step, text: t } => working_view(*action, drive, *step, t),
            Screen::Done { action, drive } => self.done_view(*action, drive),
            Screen::Failed(e) => failed_view(e),
        };
        let page = container(column![header(), body].spacing(8)).padding(Padding { top: 28.0, right: 40.0, bottom: 32.0, left: 40.0 }).width(Length::Fill).height(Length::Fill).style(|_| container::Style { background: Some(BG.into()), ..Default::default() });
        if let Screen::Confirm(action) = &self.screen {
            stack![page, opaque(self.confirm_modal(*action))].into()
        } else {
            page.into()
        }
    }

    fn pick_view(&self) -> Element<'_, Msg> {
        let intro = column![
            text("Set up a USB drive").size(30).font(BOLD).color(TEXT),
            text("RustyBoot puts a boot menu on the drive and leaves the rest as a normal drive. After that, just copy ISO files onto it.").size(15).color(TEXT2),
        ]
        .spacing(8);

        let mut list = column![].spacing(10);
        let visible: Vec<&Drive> = self.drives.iter().collect();
        if visible.is_empty() {
            list = list.push(empty_drives(self.show_all));
        }
        for d in visible {
            list = list.push(self.drive_card(d));
        }

        let sel = self.selected_drive();
        let options = row![
            column![
                text("VOLUME NAME").size(11).font(BOLD).color(TEXT3),
                text_input("RustyBoot", &self.label).on_input(Msg::Label).padding(Padding::from([9.0, 12.0])).size(14).width(Length::Fixed(190.0)).style(field_style),
            ]
            .spacing(7),
            column![
                text("BOOT PARTITION").size(11).font(BOLD).color(TEXT3),
                row![seg("64 MB", self.esp_mib == 64, Msg::Esp(64)), seg("128 MB", self.esp_mib == 128, Msg::Esp(128)), seg("256 MB", self.esp_mib == 256, Msg::Esp(256))].spacing(0),
            ]
            .spacing(7),
            space().width(Length::Fill),
            column![
                text("ADVANCED").size(11).font(BOLD).color(TEXT3),
                button(text(if self.show_all { "Hide internal drives" } else { "Show internal drives" }).size(13).color(TEXT2)).on_press(Msg::ShowAll(!self.show_all)).padding(Padding::from([9.0, 0.0])).style(|_, s| button::Style { text_color: if matches!(s, button::Status::Hovered) { TEXT } else { TEXT2 }, background: None, ..Default::default() }),
            ]
            .spacing(7)
            .align_x(iced::Alignment::End),
        ]
        .spacing(26)
        .align_y(iced::Alignment::End);

        let (primary_label, primary_action, secondary): (&str, Option<Action>, Option<Element<Msg>>) = match sel {
            Some(d) if d.has_rustyboot => (
                "Reinstall…",
                Some(Action::Install),
                Some(primary_button("Update boot menu", Some(Msg::Ask(Action::Update)), true)),
            ),
            Some(_) => ("Install…", Some(Action::Install), None),
            None => ("Install…", None, None),
        };
        let note = match sel {
            Some(d) if d.has_rustyboot => "Updating keeps your ISO files. Reinstalling erases the drive.",
            Some(_) => "Everything on the selected drive will be erased.",
            None => "Plug in a USB drive and select it.",
        };
        let mut actions = row![text(note).size(13).color(TEXT3), space().width(Length::Fill)].spacing(12).align_y(iced::Alignment::Center);
        if let Some(s) = secondary {
            actions = actions.push(s);
        }
        let install_style_secondary = sel.is_some_and(|d| d.has_rustyboot);
        actions = actions.push(primary_button(primary_label, primary_action.map(Msg::Ask), !install_style_secondary));

        column![intro, scrollable(list).height(Length::Fill).spacing(4), options, actions].spacing(22).padding(Padding { top: 18.0, ..Default::default() }).into()
    }

    fn drive_card<'a>(&'a self, d: &'a Drive) -> Element<'a, Msg> {
        let selected = self.selected.as_deref() == Some(d.path.as_str());
        let blocked = d.system;
        let mut sub = format!("{}  ·  {}", drives::fmt_size(d.size), drive_name(d));
        if !d.mounts.is_empty() && !d.system {
            sub.push_str(&format!("  ·  mounted at {}", d.mounts[0]));
        }
        if d.system {
            sub = format!("{}  ·  {}  ·  holds your running system", drives::fmt_size(d.size), drive_name(d));
        } else if !d.usb {
            sub.push_str("  ·  internal");
        }
        let icon = svg(if selected { self.usb_icon_hi.clone() } else { self.usb_icon.clone() }).width(28).height(28);
        let mut r = row![
            container(icon).width(52).height(52).center_x(Length::Fixed(52.0)).center_y(Length::Fixed(52.0)).style(move |_| container::Style {
                background: Some(if selected { alpha(ACCENT, 0.13).into() } else { RAISED.into() }),
                border: Border { radius: 12.0.into(), width: 1.0, color: if selected { alpha(ACCENT, 0.4) } else { BORDER } },
                ..Default::default()
            }),
            column![text(d.title()).size(16).font(BOLD).color(if blocked { TEXT3 } else { TEXT }), text(sub).size(13).color(TEXT3)].spacing(4).width(Length::Fill),
        ]
        .spacing(16)
        .align_y(iced::Alignment::Center);
        if d.has_rustyboot {
            r = r.push(pill("RustyBoot installed", OK));
        }
        let mut b = button(r).padding(Padding::from([14.0, 18.0])).width(Length::Fill).style(move |_, status| {
            let hover = matches!(status, button::Status::Hovered | button::Status::Pressed);
            button::Style {
                background: Some(if selected { RAISED.into() } else if hover && !blocked { alpha(RAISED, 0.6).into() } else { PANEL.into() }),
                text_color: TEXT,
                border: Border { radius: 14.0.into(), width: 1.0, color: if selected { alpha(ACCENT, 0.7) } else { BORDER } },
                ..Default::default()
            }
        });
        if !blocked {
            b = b.on_press(Msg::Select(d.path.clone()));
        }
        b.into()
    }

    fn confirm_modal(&self, action: Action) -> Element<'_, Msg> {
        let d = self.selected_drive().cloned();
        let (title, body, confirm, danger) = match (action, &d) {
            (Action::Install, Some(d)) => (
                format!("Erase {}?", d.title()),
                format!("Everything on this {} drive ({}) will be permanently deleted, then RustyBoot is installed.", drives::fmt_size(d.size), drive_name(d)),
                "Erase and install",
                true,
            ),
            (Action::Update, Some(d)) => (
                format!("Update the boot menu on {}?", d.title()),
                "Only the small boot partition is rewritten. Your ISO files are not touched.".to_string(),
                "Update",
                false,
            ),
            _ => ("Nothing selected".into(), String::new(), "OK", false),
        };
        let card = container(
            column![
                text(title).size(21).font(BOLD).color(TEXT),
                text(body).size(14).color(TEXT2),
                row![
                    space().width(Length::Fill),
                    button(text("Cancel").size(14).color(TEXT2)).on_press(Msg::Cancel).padding(Padding::from([11.0, 20.0])).style(|_, s| button::Style {
                        background: Some(if matches!(s, button::Status::Hovered) { RAISED.into() } else { Color::TRANSPARENT.into() }),
                        text_color: TEXT2,
                        border: Border { radius: 11.0.into(), width: 1.0, color: BORDER2 },
                        ..Default::default()
                    }),
                    button(text(confirm).size(14).font(BOLD).color(Color::WHITE)).on_press(Msg::Confirm).padding(Padding::from([11.0, 22.0])).style(move |_, s| button::Style {
                        background: Some(if danger { DANGER } else { ACCENT }).map(|c| if matches!(s, button::Status::Hovered) { alpha(c, 0.88) } else { c }).map(Into::into),
                        text_color: Color::WHITE,
                        border: Border { radius: 11.0.into(), ..Default::default() },
                        ..Default::default()
                    }),
                ]
                .spacing(10),
            ]
            .spacing(14),
        )
        .padding(28)
        .width(Length::Fixed(480.0))
        .style(|_| container::Style { background: Some(PANEL.into()), border: Border { radius: 18.0.into(), width: 1.0, color: BORDER2 }, ..Default::default() });
        container(card).center(Length::Fill).style(|_| container::Style { background: Some(alpha(Color::BLACK, 0.7).into()), ..Default::default() }).into()
    }

    fn done_view(&self, action: Action, drive: &Drive) -> Element<'_, Msg> {
        // After the table is re-read the desktop usually mounts the data partition.
        let mount = self.drives.iter().find(|d| d.path == drive.path).and_then(|d| d.mounts.iter().find(|m| m.contains(&self.label) || m.contains("RustyBoot")).or(d.mounts.first())).cloned();
        let steps = column![
            step_line("1", "Copy ISO files onto the drive", "Use your file manager. Folders are fine."),
            step_line("2", "Restart and boot from the USB drive", "Use your firmware's boot menu (often F12, F11 or Esc). Secure Boot must be off."),
            step_line("3", "Pick an image from the list", "Edit the kernel command line with F2 if you need to."),
        ]
        .spacing(18);
        let mut actions = row![space().width(Length::Fill)].spacing(10);
        if let Some(m) = mount {
            actions = actions.push(secondary_button("Open drive", Msg::OpenDrive(m)));
        }
        actions = actions.push(primary_button("Done", Some(Msg::Back), true));
        column![
            space().height(26),
            row![check_badge(), column![text(if action == Action::Install { "RustyBoot is ready" } else { "Boot menu updated" }).size(30).font(BOLD).color(TEXT), text(format!("{}  ·  {}", drive.title(), drive_name(drive))).size(14).color(TEXT3)].spacing(6)].spacing(18).align_y(iced::Alignment::Center),
            space().height(12),
            container(steps).padding(28).width(Length::Fill).style(|_| container::Style { background: Some(PANEL.into()), border: Border { radius: 16.0.into(), width: 1.0, color: BORDER }, ..Default::default() }),
            space().height(Length::Fill),
            actions,
        ]
        .spacing(14)
        .into()
    }
}

fn spawn_worker(mut tx: mpsc::Sender<Msg>, action: Action, device: &str, label: &str, esp: u64) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "rustyboot-installer".into());
    let mut cmd = platform::worker_command(&exe);
    cmd.arg("--worker").arg(if action == Action::Install { "install" } else { "update" }).args(["--device", device, "--label", label, "--esp-mib", &esp.to_string()]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    std::thread::spawn(move || {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.try_send(Msg::Line(format!("ERROR couldn't start the installer helper ({e}). {}", platform::WORKER_MISSING)));
                let _ = tx.try_send(Msg::Exit(Some(1)));
                return;
            }
        };
        if let Some(out) = child.stdout.take() {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.try_send(Msg::Line(line));
            }
        }
        let code = child.wait().ok().and_then(|s| s.code());
        let _ = tx.try_send(Msg::Exit(code));
    });
}

/// How a drive is named on screen: the device path on Linux, "Disk 1" on Windows.
fn drive_name(d: &Drive) -> &str {
    if cfg!(windows) { &d.name } else { &d.path }
}

fn header<'a>() -> Element<'a, Msg> {
    row![
        container(text("R").size(19).font(BOLD).color(BG)).center_x(Length::Fixed(34.0)).center_y(Length::Fixed(34.0)).style(|_| container::Style { background: Some(ACCENT.into()), border: Border { radius: 10.0.into(), ..Default::default() }, ..Default::default() }),
        text("RustyBoot").size(21).font(BOLD).color(TEXT),
        space().width(Length::Fill),
        text(format!("v{}", env!("CARGO_PKG_VERSION"))).size(13).color(TEXT3).font(MONO),
    ]
    .spacing(12)
    .align_y(iced::Alignment::Center)
    .into()
}

fn working_view<'a>(action: Action, drive: &'a Drive, step: Option<usize>, status: &'a str) -> Element<'a, Msg> {
    let shown: Vec<&str> = if action == Action::Install { STEPS.to_vec() } else { vec![STEPS[0], STEPS[3], STEPS[4]] };
    let cur_idx = step.and_then(|s| shown.iter().position(|x| *x == STEPS[s.min(STEPS.len() - 1)]));
    let frac = match cur_idx {
        Some(i) => (i as f32 + 0.5) / shown.len() as f32,
        None => 0.02,
    };
    let mut list = column![].spacing(16);
    for (i, s) in shown.iter().enumerate() {
        let state = match cur_idx {
            Some(c) if i < c => 2,
            Some(c) if i == c => 1,
            _ => 0,
        };
        list = list.push(
            row![
                dot(state),
                text(*s).size(16).color(match state { 2 => TEXT3, 1 => TEXT, _ => TEXT3 }).font(if state == 1 { BOLD } else { SANS }),
            ]
            .spacing(14)
            .align_y(iced::Alignment::Center),
        );
    }
    column![
        space().height(26),
        text(if action == Action::Install { "Installing RustyBoot" } else { "Updating the boot menu" }).size(30).font(BOLD).color(TEXT),
        text(format!("{}  ·  {}  ·  {}", drive.title(), drives::fmt_size(drive.size), drive_name(drive))).size(14).color(TEXT3),
        space().height(14),
        container(list).padding(28).width(Length::Fill).style(|_| container::Style { background: Some(PANEL.into()), border: Border { radius: 16.0.into(), width: 1.0, color: BORDER }, ..Default::default() }),
        space().height(Length::Fill),
        text(if step.is_none() { status.to_string() } else { "Don't unplug the drive until this finishes.".to_string() }).size(13).color(TEXT3),
        progress_bar(0.0..=1.0, frac).girth(6).style(|_| progress_bar::Style { background: BORDER.into(), bar: ACCENT.into(), border: Border { radius: 3.0.into(), ..Default::default() } }),
    ]
    .spacing(12)
    .into()
}

fn failed_view<'a>(err: &'a str) -> Element<'a, Msg> {
    column![
        space().height(26),
        row![
            container(text("!").size(26).font(BOLD).color(DANGER)).center_x(Length::Fixed(56.0)).center_y(Length::Fixed(56.0)).style(|_| container::Style { background: Some(alpha(DANGER, 0.13).into()), border: Border { radius: 28.0.into(), width: 1.0, color: alpha(DANGER, 0.45) }, ..Default::default() }),
            column![text("That didn't work").size(30).font(BOLD).color(TEXT), text("Nothing more was changed after the error below.").size(14).color(TEXT3)].spacing(6),
        ]
        .spacing(18)
        .align_y(iced::Alignment::Center),
        space().height(12),
        container(text(err).size(15).color(TEXT).font(MONO)).padding(24).width(Length::Fill).style(|_| container::Style { background: Some(PANEL.into()), border: Border { radius: 16.0.into(), width: 1.0, color: alpha(DANGER, 0.4) }, ..Default::default() }),
        space().height(Length::Fill),
        row![space().width(Length::Fill), primary_button("Back", Some(Msg::Back), true)],
    ]
    .spacing(14)
    .into()
}

fn empty_drives<'a>(all: bool) -> Element<'a, Msg> {
    container(
        column![
            text("No USB drives found").size(17).font(BOLD).color(TEXT),
            text(if all { "No drives at all were detected." } else { "Plug one in. It shows up here automatically." }).size(14).color(TEXT3),
        ]
        .spacing(6)
        .align_x(iced::Alignment::Center),
    )
    .center_x(Length::Fill)
    .padding(Padding::from([46.0, 0.0]))
    .style(|_| container::Style { background: Some(PANEL.into()), border: Border { radius: 14.0.into(), width: 1.0, color: BORDER }, ..Default::default() })
    .into()
}

fn pill<'a>(label: &'a str, c: Color) -> Element<'a, Msg> {
    container(text(label).size(12).font(BOLD).color(c)).padding(Padding::from([5.0, 11.0])).style(move |_| container::Style { background: Some(alpha(c, 0.12).into()), border: Border { radius: 20.0.into(), width: 1.0, color: alpha(c, 0.35) }, ..Default::default() }).into()
}

fn dot<'a>(state: u8) -> Element<'a, Msg> {
    let (fill, border) = match state {
        2 => (ACCENT, ACCENT),
        1 => (alpha(ACCENT, 0.18), ACCENT),
        _ => (Color::TRANSPARENT, BORDER2),
    };
    container(if state == 2 { text("✓").size(12).font(BOLD).color(BG) } else { text("") }).center_x(Length::Fixed(22.0)).center_y(Length::Fixed(22.0)).style(move |_| container::Style { background: Some(fill.into()), border: Border { radius: 11.0.into(), width: 1.5, color: border }, ..Default::default() }).into()
}

fn check_badge<'a>() -> Element<'a, Msg> {
    container(text("✓").size(28).font(BOLD).color(OK)).center_x(Length::Fixed(56.0)).center_y(Length::Fixed(56.0)).style(|_| container::Style { background: Some(alpha(OK, 0.13).into()), border: Border { radius: 28.0.into(), width: 1.0, color: alpha(OK, 0.45) }, ..Default::default() }).into()
}

fn step_line<'a>(n: &'a str, title: &'a str, sub: &'a str) -> Element<'a, Msg> {
    row![
        container(text(n).size(14).font(BOLD).color(ACCENT)).center_x(Length::Fixed(30.0)).center_y(Length::Fixed(30.0)).style(|_| container::Style { background: Some(alpha(ACCENT, 0.14).into()), border: Border { radius: 15.0.into(), ..Default::default() }, ..Default::default() }),
        column![text(title).size(16).font(BOLD).color(TEXT), text(sub).size(14).color(TEXT3)].spacing(3),
    ]
    .spacing(16)
    .into()
}

fn primary_button<'a>(label: &'a str, on: Option<Msg>, filled: bool) -> Element<'a, Msg> {
    let enabled = on.is_some();
    let mut b = button(text(label).size(15).font(BOLD).color(if !enabled { TEXT3 } else if filled { BG } else { TEXT })).padding(Padding::from([12.0, 26.0])).style(move |_, s| {
        let hover = matches!(s, button::Status::Hovered | button::Status::Pressed);
        let (bg, border) = if !enabled {
            (RAISED, BORDER)
        } else if filled {
            (if hover { alpha(ACCENT, 0.9) } else { ACCENT }, Color::TRANSPARENT)
        } else {
            (if hover { RAISED } else { Color::TRANSPARENT }, BORDER2)
        };
        button::Style { background: Some(bg.into()), text_color: TEXT, border: Border { radius: Radius::from(12.0), width: 1.0, color: border }, ..Default::default() }
    });
    if let Some(m) = on {
        b = b.on_press(m);
    }
    b.into()
}

fn secondary_button<'a>(label: &'a str, on: Msg) -> Element<'a, Msg> {
    primary_button(label, Some(on), false)
}

fn seg<'a>(label: &'a str, active: bool, on: Msg) -> Element<'a, Msg> {
    button(text(label).size(13).color(if active { TEXT } else { TEXT2 })).on_press(on).padding(Padding::from([9.0, 14.0])).style(move |_, s| button::Style {
        background: Some(if active { RAISED } else if matches!(s, button::Status::Hovered) { alpha(RAISED, 0.5) } else { FIELD }.into()),
        text_color: TEXT,
        border: Border { radius: 9.0.into(), width: 1.0, color: if active { alpha(ACCENT, 0.7) } else { BORDER } },
        ..Default::default()
    }).into()
}

fn field_style(_: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: FIELD.into(),
        border: Border { radius: 9.0.into(), width: 1.0, color: if focused { alpha(ACCENT, 0.8) } else { BORDER } },
        icon: TEXT3,
        placeholder: TEXT3,
        value: TEXT,
        selection: alpha(ACCENT, 0.35),
    }
}

/// Stand-in drives for screenshots (`RUSTYBOOT_FAKE=1`).
fn fake_drives() -> Vec<Drive> {
    let drive = |n: u32, size: u64, vendor: &str, model: &str, usb: bool, mount: &str, system: bool, has_rustyboot: bool| {
        let linux = format!("sd{}", (b'a' + n as u8) as char);
        let (name, path) = if cfg!(windows) { (format!("Disk {n}"), format!(r"\\.\PhysicalDrive{n}")) } else { (linux.clone(), format!("/dev/{linux}")) };
        let mounts = if mount.is_empty() { vec![] } else { vec![mount.to_string()] };
        Drive { name, path, size, vendor: vendor.into(), model: model.into(), removable: usb, usb, mounts, system, has_rustyboot }
    };
    let (stick_mount, system_mount) = if cfg!(windows) { ("E:\\", "C:\\") } else { ("/run/media/you/RustyBoot", "/") };
    vec![
        drive(1, 32_000_000_000, "Kingston", "DataTraveler 3.0", true, stick_mount, false, true),
        drive(2, 128_000_000_000, "SanDisk", "Extreme Pro", true, "", false, false),
        drive(0, 512_000_000_000, "Samsung", "SSD 870", false, system_mount, true, false),
    ]
}
