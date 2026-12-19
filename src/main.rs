//! A light screen recorder for COSMIC: record, pause, stop, then edit the
//! video on a timeline with trims, smooth zooms and backgrounds, and export.
//! Recording and rendering use the CPU only.

mod area;
mod files;
mod media;
mod overlay;
mod project;
mod recorder;
mod render;
mod timeline;
mod tray;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cosmic::app::{Core, Settings, Task};
use cosmic::iced::keyboard::{key::Named, Key};
use cosmic::iced::widget::{canvas, Stack};
use cosmic::iced::{event, Alignment, Event, Length, Size, Subscription};
use cosmic::widget::{self, image::Handle};
use cosmic::{Application, ApplicationExt, Element};

use area::{Area, AreaPicker, SetArea};
use media::{ExportEvent, Format, Info, PlayEvent, Playback};
use overlay::{FocusBox, SetFocus};
use project::{Camera, Fill, Project};
use timeline::{Edit, Timeline};

const SMALL: Size = Size::new(560.0, 380.0);
const LARGE: Size = Size::new(1040.0, 660.0);
/// The Preferences window: tall enough to show every option.
/// COSMIC opens new windows at most about two thirds of the screen tall, so
/// this fits a 768-pixel laptop screen.
const PREFERENCES: Size = Size::new(560.0, 500.0);

const SOLIDS: [[u8; 3]; 2] = [[24, 24, 28], [238, 238, 242]];
const GRADIENTS: [([u8; 3], [u8; 3]); 6] = [
    ([99, 102, 241], [236, 72, 153]),
    ([14, 165, 233], [34, 197, 94]),
    ([249, 115, 22], [234, 179, 8]),
    ([168, 85, 247], [59, 130, 246]),
    ([244, 63, 94], [251, 146, 60]),
    ([30, 41, 59], [71, 85, 105]),
];
const THUMB: (u32, u32) = (64, 36);

fn main() -> cosmic::iced::Result {
    // `cosmic-screen-recorder video.mp4` opens a video straight in the editor.
    let open = std::env::args_os().nth(1).map(PathBuf::from).filter(|p| p.is_file());
    let size = if open.is_some() { LARGE } else { SMALL };
    let settings = Settings::default().size(size).transparent(false);
    cosmic::app::run::<App>(settings, open)
}

enum Mode {
    Idle,
    /// The "what do you want to record" dialog is open.
    Choosing,
    /// Full screen over a still of the chosen screen: drag to pick the area
    /// to record.
    Picking {
        /// The still as captured.
        still: Arc<Vec<u8>>,
        /// What is shown: the still, then a copy at the window's exact pixel
        /// size so it is drawn without scaling.
        shown: Handle,
        /// The pixel size `shown` was made for.
        fitted: Option<(u32, u32)>,
        w: u32,
        h: u32,
        area: Option<Area>,
    },
    Recording {
        paused: bool,
        busy: bool,
        /// Time recorded before the current run.
        before: Duration,
        since: Option<Instant>,
    },
    Saving,
    Editor(Box<Editor>),
}

struct Editor {
    path: PathBuf,
    info: Option<Info>,
    project: Project,
    /// Decoded source frame at `pos` (preview decode size).
    src: Option<Arc<Vec<u8>>>,
    /// Rendered preview frame.
    frame: Option<Handle>,
    bg_key: u64,
    background: Arc<Vec<u8>>,
    /// Wallpapers loaded at preview size.
    wallpapers: HashMap<PathBuf, Arc<Vec<u8>>>,
    pos: f64,
    playing: bool,
    play_from: f64,
    run: u64,
    loading_frame: bool,
    wanted: Option<f64>,
    selected: Option<usize>,
    /// Export progress (0..1) while exporting.
    export: Option<f32>,
    /// Pixels the preview has on screen.
    area: Option<(u32, u32)>,
    /// What is typed in the file name box.
    name: String,
}

struct Swatch {
    fill: Fill,
    thumb: Option<Handle>,
}

struct App {
    core: Core,
    mode: Mode,
    note: Option<String>,
    swatches: Vec<Swatch>,
    /// Settings kept between runs (shown in the Preferences window).
    settings: files::Settings,
    /// The Preferences window, while open.
    preferences: Option<cosmic::iced::window::Id>,
    /// Where the last export went, for the next Save dialog.
    export_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
enum Message {
    Record,
    /// Record part of a screen: choose the screen, then the area.
    RecordArea,
    Picked(Result<recorder::Shot, String>),
    SetArea(SetArea),
    StartArea,
    CancelArea,
    /// The area picker's size on screen (logical pixels).
    PickerSize(Size),
    /// The still, scaled for a window of this pixel size.
    StillFitted((u32, u32), (u32, u32, Vec<u8>)),
    /// Recording started; says what is recorded, e.g. "eDP-1".
    Started(Result<String, String>),
    /// Chosen in the panel indicator's menu.
    Tray(tray::Action),
    /// A background job finished with nothing to report.
    Done,
    Pause,
    Resume,
    Toggled(bool, Result<(), String>),
    Stop,
    Discard,
    Discarded,
    Saved(Result<PathBuf, String>),
    Tick,
    Checked(Result<(), String>),
    // Editor
    Probed(Result<Info, String>),
    FrameLoaded(f64, Option<Arc<Vec<u8>>>),
    PlayPause,
    Play(PlayEvent),
    Timeline(Edit),
    Focus(SetFocus),
    AddZoomHere,
    DeleteZoom,
    ZoomScale(f32),
    SetFill(usize),
    Padding(f32),
    Radius(f32),
    Shadow(bool),
    WallpaperLoaded(PathBuf, Option<Arc<Vec<u8>>>),
    ThumbLoaded(usize, Option<Arc<Vec<u8>>>),
    Export,
    SetFormat(usize),
    Exported(ExportEvent),
    OpenFolder(PathBuf),
    NewRecording,
    /// Change the folder new recordings are saved in.
    ChooseFolder,
    FolderChosen(Option<PathBuf>),
    /// The file name box in the editor.
    NameInput(String),
    Rename,
    /// Move the recording to another folder.
    MoveRecording,
    MoveTo(Option<PathBuf>),
    Moved(Result<PathBuf, String>),
    ExportTo(Option<PathBuf>),
    SystemSound(bool),
    Microphone(bool),
    /// Open or close the Preferences window.
    ToggleSettings,
    /// Move the Preferences window (dragging its header).
    DragPreferences,
    /// A window was closed.
    WindowClosed(cosmic::iced::window::Id),
    /// Index into `files::FRAME_RATES`.
    SetFrameRate(usize),
    /// Index into `files::Quality::ALL`.
    SetQuality(usize),
    /// Show the mouse pointer in recordings.
    SetCursor(bool),
    /// Index into `files::CONTAINERS`.
    SetContainer(usize),
    /// The preview area's size on screen (logical pixels).
    PreviewArea(Size),
}

impl From<Edit> for Message {
    fn from(e: Edit) -> Self {
        Message::Timeline(e)
    }
}

impl From<SetArea> for Message {
    fn from(a: SetArea) -> Self {
        Message::SetArea(a)
    }
}

impl From<SetFocus> for Message {
    fn from(f: SetFocus) -> Self {
        Message::Focus(f)
    }
}

fn clock(secs: f64) -> String {
    let secs = secs.max(0.0);
    let m = (secs / 60.0).floor() as u64;
    let s = secs - m as f64 * 60.0;
    format!("{m}:{s:04.1}")
}

fn short_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn wallpaper_paths() -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = std::fs::read_dir("/usr/share/backgrounds/cosmic")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.to_string_lossy().to_lowercase();
            (n.ends_with(".jpg") || n.ends_with(".png")) && !n.contains("logo")
        })
        .collect();
    list.sort();
    list
}

fn app_action(m: Message) -> cosmic::Action<Message> {
    cosmic::Action::App(m)
}

fn hide_tray() -> Task<Message> {
    Task::perform(tray::hide(), |_| app_action(Message::Done))
}

impl Editor {
    fn new(path: PathBuf) -> Self {
        Self {
            info: None,
            project: Project::new(0.0),
            src: None,
            frame: None,
            bg_key: 0,
            background: Arc::new(Vec::new()),
            wallpapers: HashMap::new(),
            pos: 0.0,
            playing: false,
            play_from: 0.0,
            run: 0,
            loading_frame: false,
            wanted: None,
            selected: None,
            export: None,
            area: None,
            name: files::stem(&path),
            path,
        }
    }

    fn duration(&self) -> f64 {
        self.info.as_ref().map(|i| i.duration).unwrap_or(0.0)
    }

    /// Redraws the background if its settings changed. Returns a task when a
    /// wallpaper still has to be loaded.
    fn update_background(&mut self) -> Task<Message> {
        let Some(i) = self.info.clone() else {
            return Task::none();
        };
        let bg = &self.project.bg;
        let key = bg.key(i.pre_w, i.pre_h, i.src_w, i.src_h);
        if key == self.bg_key && !self.background.is_empty() {
            return Task::none();
        }
        let mut task = Task::none();
        let wallpaper = match &bg.fill {
            Fill::Wallpaper(p) => match self.wallpapers.get(p) {
                Some(px) => Some(px.clone()),
                None => {
                    let p = p.clone();
                    task = Task::perform(media::load_image(p.clone(), i.pre_w, i.pre_h), move |px| {
                        app_action(Message::WallpaperLoaded(p.clone(), px))
                    });
                    None
                }
            },
            _ => None,
        };
        self.background = Arc::new(render::draw_background(
            bg,
            i.pre_w,
            i.pre_h,
            i.src_w,
            i.src_h,
            wallpaper.as_deref().map(|v| &v[..]),
        ));
        // Draw again once the wallpaper arrives.
        self.bg_key = if wallpaper.is_none() && matches!(bg.fill, Fill::Wallpaper(_)) {
            0
        } else {
            key
        };
        task
    }

    /// Renders the still preview from the current source frame.
    fn rerender(&mut self) {
        let (Some(i), Some(src)) = (&self.info, &self.src) else {
            return;
        };
        // While choosing where a zoom points, show the whole frame.
        let cam = if self.selected.is_some() {
            Camera {
                scale: 1.0,
                cx: 0.5,
                cy: 0.5,
            }
        } else {
            self.project.camera(self.pos)
        };
        let mut out = vec![0u8; render::Yuv::size(i.pre_w, i.pre_h)];
        render::render(
            src,
            i.dec_w,
            i.dec_h,
            &self.background,
            &self.project.bg,
            cam,
            i.pre_w,
            i.pre_h,
            &mut out,
        );
        let rgba = render::yuv_to_rgba(&out, i.pre_w, i.pre_h);
        self.frame = Some(Handle::from_rgba(i.pre_w, i.pre_h, rgba));
    }

    /// Call after any change to the edits.
    fn edited(&mut self) -> Task<Message> {
        let task = self.update_background();
        if self.playing {
            // Restart playback from here with the new edits.
            self.play_from = self.pos;
            self.run += 1;
        } else {
            self.rerender();
        }
        task
    }

    fn request_frame(&mut self, at: f64) -> Task<Message> {
        let Some(info) = self.info.clone() else {
            return Task::none();
        };
        if self.loading_frame {
            self.wanted = Some(at);
            return Task::none();
        }
        self.loading_frame = true;
        Task::perform(media::frame_at(self.path.clone(), at, info), move |px| {
            app_action(Message::FrameLoaded(at, px))
        })
    }

    fn seek(&mut self, t: f64) -> Task<Message> {
        self.playing = false;
        self.pos = t.clamp(0.0, self.duration());
        self.request_frame(self.pos)
    }
}

impl App {
    fn resize(&mut self, size: Size) -> Task<Message> {
        match self.core.main_window_id() {
            Some(id) => cosmic::iced::window::resize(id, size),
            None => Task::none(),
        }
    }

    fn record_options(&self) -> recorder::Options {
        recorder::Options {
            audio: self.settings.audio,
            fps: self.settings.fps,
            crf: self.settings.quality.record_crf(),
            cursor: self.settings.cursor,
        }
    }

    fn export_options(&self) -> media::ExportOptions {
        media::ExportOptions {
            fps: self.settings.fps,
            crf: self.settings.quality.export_crf(),
        }
    }

    /// What the Preferences window shows.
    fn settings_view(&self) -> Element<'_, Message> {
        use cosmic::widget::settings;
        let s = &self.settings;
        let fps = files::FRAME_RATES.iter().position(|f| *f == s.fps);
        let quality = files::Quality::ALL.iter().position(|q| *q == s.quality);
        let container = files::CONTAINERS.iter().position(|c| *c == s.container);
        let folder = widget::row::with_children(vec![
            widget::text::body(files::folder_label(&s.folder)).into(),
            widget::button::text("Change\u{2026}")
                .on_press(Message::ChooseFolder)
                .into(),
        ])
        .spacing(cosmic::theme::active().cosmic().spacing.space_xs)
        .align_y(Alignment::Center);
        let recording = settings::section()
            .title("Recording")
            .add(settings::item(
                "Frame rate",
                widget::dropdown(&files::FRAME_RATE_LABELS[..], fps, Message::SetFrameRate),
            ))
            .add(settings::item(
                "Quality",
                widget::dropdown(&files::Quality::LABELS[..], quality, Message::SetQuality),
            ))
            .add(settings::item(
                "Show mouse pointer",
                widget::toggler(s.cursor).on_toggle(Message::SetCursor),
            ))
            .add(settings::item(
                "Sound",
                widget::row::with_children(vec![
                    widget::checkbox(s.audio.system)
                        .label("System")
                        .on_toggle(Message::SystemSound)
                        .into(),
                    widget::checkbox(s.audio.mic)
                        .label("Microphone")
                        .on_toggle(Message::Microphone)
                        .into(),
                ])
                .spacing(cosmic::theme::active().cosmic().spacing.space_m),
            ))
            .add(settings::item(
                "Save as",
                widget::dropdown(&files::CONTAINER_LABELS[..], container, Message::SetContainer),
            ))
            .add(settings::item("Save to", folder));
        let export = settings::section()
            .title("Export")
            .add(settings::item(
                "Format",
                widget::dropdown(&Format::LABELS[..], Some(s.export), Message::SetFormat),
            ));
        let mut col = widget::column::with_children(vec![recording.into(), export.into()])
            .spacing(cosmic::theme::active().cosmic().spacing.space_m);
        if matches!(self.mode, Mode::Recording { .. } | Mode::Choosing | Mode::Picking { .. }) {
            col = col.push(widget::text::caption(
                "Changes apply from the next recording.",
            ));
        }
        col.into()
    }

    /// Shows the time recorded and pause state in the panel indicator.
    fn sync_tray(&self) -> Task<Message> {
        let Mode::Recording {
            paused, before, since, ..
        } = &self.mode
        else {
            return Task::none();
        };
        let secs = (*before + since.map(|t| t.elapsed()).unwrap_or_default()).as_secs();
        Task::perform(tray::update(secs, *paused), |_| app_action(Message::Done))
    }

    /// Fills the screen while an area is picked, and goes back after.
    fn full_screen(&mut self, on: bool) -> Task<Message> {
        self.core.window.show_headerbar = !on;
        let Some(id) = self.core.main_window_id() else {
            return Task::none();
        };
        if on {
            cosmic::iced::window::set_mode(id, cosmic::iced::window::Mode::Fullscreen)
        } else {
            Task::batch([
                cosmic::iced::window::set_mode(id, cosmic::iced::window::Mode::Windowed),
                cosmic::iced::window::resize(id, SMALL),
            ])
        }
    }

    fn open_editor(&mut self, path: PathBuf) -> Task<Message> {
        self.mode = Mode::Editor(Box::new(Editor::new(path.clone())));
        let probe = Task::perform(media::probe(path), |r| app_action(Message::Probed(r)));
        Task::batch([probe, self.resize(LARGE)])
    }

    fn editor(&mut self) -> Option<&mut Editor> {
        match &mut self.mode {
            Mode::Editor(ed) => Some(ed),
            _ => None,
        }
    }
}

impl Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = Option<PathBuf>;
    type Message = Message;

    const APP_ID: &'static str = "io.github.urdadx.CosmicScreenRecorder";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn view_window(&self, id: cosmic::iced::window::Id) -> Element<'_, Message> {
        if self.preferences != Some(id) {
            return widget::Space::new().into();
        }
        let spacing = cosmic::theme::active().cosmic().spacing;
        let header = widget::header_bar()
            .title("Preferences")
            .focused(true)
            .on_drag(Message::DragPreferences)
            .on_close(Message::ToggleSettings);
        let body = widget::container(self.settings_view())
            .padding([spacing.space_xxs, spacing.space_m, spacing.space_m, spacing.space_m]);
        let page = widget::column::with_children(vec![
            header.into(),
            widget::scrollable(body).height(Length::Fill).into(),
        ]);
        widget::container(page)
            .width(Length::Fill)
            .height(Length::Fill)
            .class(cosmic::theme::Container::Background)
            .into()
    }

    fn on_close_requested(&self, id: cosmic::iced::window::Id) -> Option<Message> {
        Some(Message::WindowClosed(id))
    }

    fn on_escape(&mut self) -> Task<Message> {
        match self.preferences {
            Some(id) => cosmic::iced::window::close(id),
            None => Task::none(),
        }
    }

    fn init(core: Core, open: Option<PathBuf>) -> (Self, Task<Message>) {
        // Background choices: none, plain colours, gradients, wallpapers.
        let mut swatches = vec![Swatch {
            fill: Fill::None,
            thumb: None,
        }];
        let fills = SOLIDS
            .iter()
            .map(|c| Fill::Solid(*c))
            .chain(GRADIENTS.iter().map(|(a, b)| Fill::Gradient(*a, *b)));
        for fill in fills {
            let bg = project::Background {
                fill: fill.clone(),
                padding: 0.0,
                radius: 0.0,
                shadow: false,
            };
            let yuv = render::draw_background(&bg, THUMB.0, THUMB.1, THUMB.0, THUMB.1, None);
            let px = render::yuv_to_rgba(&yuv, THUMB.0, THUMB.1);
            swatches.push(Swatch {
                fill,
                thumb: Some(Handle::from_rgba(THUMB.0, THUMB.1, px)),
            });
        }
        let mut tasks = Vec::new();
        let mut to_load = Vec::new();
        for path in wallpaper_paths() {
            to_load.push((swatches.len(), path.clone()));
            swatches.push(Swatch {
                fill: Fill::Wallpaper(path),
                thumb: None,
            });
        }
        tasks.push(Task::run(media::load_thumbs(to_load, THUMB.0, THUMB.1), |(i, px)| {
            app_action(Message::ThumbLoaded(i, px))
        }));

        let mut app = App {
            core,
            mode: Mode::Idle,
            note: None,
            swatches,
            settings: files::Settings::load(),
            preferences: None,
            export_dir: None,
        };
        app.core.set_auto_blur(Default::default());
        if let Some(id) = app.core.main_window_id() {
            tasks.push(app.set_window_title("Screen Recorder".into(), id));
        }
        if let Some(path) = open {
            tasks.push(app.open_editor(path));
        }
        (app, Task::batch(tasks))
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Record | Message::NewRecording => {
                self.note = None;
                self.mode = Mode::Choosing;
                let resize = self.resize(SMALL);
                let begin = Task::perform(recorder::begin(self.record_options()), |r| app_action(Message::Started(r)));
                return Task::batch([resize, begin]);
            }
            Message::RecordArea => {
                self.note = None;
                self.mode = Mode::Choosing;
                let resize = self.resize(SMALL);
                let pick = Task::perform(recorder::pick(self.settings.cursor), |r| app_action(Message::Picked(r)));
                return Task::batch([resize, pick]);
            }
            Message::Picked(Ok(shot)) => {
                self.mode = Mode::Picking {
                    shown: Handle::from_rgba(shot.w, shot.h, shot.rgba.as_ref().clone()),
                    still: shot.rgba,
                    fitted: None,
                    w: shot.w,
                    h: shot.h,
                    area: None,
                };
                return self.full_screen(true);
            }
            Message::Picked(Err(e)) => {
                self.mode = Mode::Idle;
                if e != "Cancelled" {
                    self.note = Some(e);
                }
            }
            Message::PickerSize(size) => {
                let scale = self.core.scale_factor();
                if let Mode::Picking { still, fitted, w, h, .. } = &mut self.mode {
                    let px = ((size.width * scale).round() as u32, (size.height * scale).round() as u32);
                    if px.0 < 16 || px.1 < 16 || *fitted == Some(px) {
                        return Task::none();
                    }
                    *fitted = Some(px);
                    let (still, w, h) = (still.clone(), *w, *h);
                    return Task::perform(
                        async move { area::fit_rgba(&still, w, h, px.0, px.1) },
                        move |r| app_action(Message::StillFitted(px, r)),
                    );
                }
            }
            Message::StillFitted(px, (sw, sh, rgba)) => {
                if let Mode::Picking { shown, fitted, .. } = &mut self.mode {
                    if *fitted == Some(px) {
                        *shown = Handle::from_rgba(sw, sh, rgba);
                    }
                }
            }
            Message::SetArea(SetArea(a)) => {
                if let Mode::Picking { area, .. } = &mut self.mode {
                    *area = Some(a);
                }
            }
            Message::StartArea => {
                if let Mode::Picking { area: Some(a), .. } = &self.mode {
                    if !a.usable() {
                        return Task::none();
                    }
                    let crop = recorder::Crop {
                        x: a.x.round() as u32,
                        y: a.y.round() as u32,
                        w: a.w.round() as u32,
                        h: a.h.round() as u32,
                    };
                    self.mode = Mode::Choosing;
                    let begin = Task::perform(recorder::begin_area(self.record_options(), crop), |r| {
                        app_action(Message::Started(r))
                    });
                    return Task::batch([self.full_screen(false), begin]);
                }
            }
            Message::CancelArea => {
                if matches!(self.mode, Mode::Picking { .. }) {
                    self.mode = Mode::Idle;
                    let close = Task::perform(recorder::drop_pick(), |_| app_action(Message::Discarded));
                    return Task::batch([self.full_screen(false), close]);
                }
            }
            Message::Started(Ok(what)) => {
                self.mode = Mode::Recording {
                    paused: false,
                    busy: false,
                    before: Duration::ZERO,
                    since: Some(Instant::now()),
                };
                return Task::perform(tray::show(what), |_| app_action(Message::Done));
            }
            Message::Tray(action) => match action {
                tray::Action::PauseResume => {
                    if let Mode::Recording { paused, .. } = self.mode {
                        return self.update(if paused { Message::Resume } else { Message::Pause });
                    }
                }
                tray::Action::Stop => return self.update(Message::Stop),
                tray::Action::Show => {
                    if let Some(id) = self.core.main_window_id() {
                        return Task::batch([
                            cosmic::iced::window::minimize(id, false),
                            cosmic::iced::window::gain_focus(id),
                        ]);
                    }
                }
            },
            Message::Started(Err(e)) => {
                self.mode = Mode::Idle;
                if e != "Cancelled" {
                    self.note = Some(e);
                }
            }
            Message::Pause | Message::Resume => {
                let pause = matches!(message, Message::Pause);
                if let Mode::Recording { busy, .. } = &mut self.mode {
                    if *busy {
                        return Task::none();
                    }
                    *busy = true;
                    return if pause {
                        Task::perform(recorder::pause(), |r| app_action(Message::Toggled(true, r)))
                    } else {
                        Task::perform(recorder::resume(), |r| app_action(Message::Toggled(false, r)))
                    };
                }
            }
            Message::Toggled(paused_now, result) => {
                if let Mode::Recording {
                    paused,
                    busy,
                    before,
                    since,
                } = &mut self.mode
                {
                    *busy = false;
                    match result {
                        Ok(()) if paused_now => {
                            if let Some(t) = since.take() {
                                *before += t.elapsed();
                            }
                            *paused = true;
                        }
                        Ok(()) => {
                            *since = Some(Instant::now());
                            *paused = false;
                        }
                        Err(e) => self.note = Some(e),
                    }
                    return self.sync_tray();
                }
            }
            Message::Stop => {
                if matches!(self.mode, Mode::Recording { .. }) {
                    self.mode = Mode::Saving;
                    let finish = Task::perform(recorder::finish(self.settings.folder.clone(), self.settings.container), |r| {
                        app_action(Message::Saved(r))
                    });
                    return Task::batch([hide_tray(), finish]);
                }
            }
            Message::Discard => {
                self.mode = Mode::Saving;
                let cancel = Task::perform(recorder::cancel(), |_| app_action(Message::Discarded));
                return Task::batch([hide_tray(), cancel]);
            }
            Message::Discarded => {
                if !matches!(self.mode, Mode::Picking { .. }) {
                    self.mode = Mode::Idle;
                }
            }
            Message::Saved(Ok(path)) => {
                self.note = Some(format!(
                    "Recording saved to {} as \u{201c}{}\u{201d}",
                    files::folder_label(path.parent().unwrap_or(&path)),
                    short_name(&path)
                ));
                return self.open_editor(path);
            }
            Message::Saved(Err(e)) => {
                self.mode = Mode::Idle;
                self.note = Some(e);
            }
            Message::Tick => {
                let check = Task::perform(recorder::check(), |r| app_action(Message::Checked(r)));
                return Task::batch([check, self.sync_tray()]);
            }
            Message::Checked(Err(e)) => {
                // The stream ended (shared window closed, or sharing stopped
                // from the panel): keep what was recorded.
                self.note = Some(e);
                if matches!(self.mode, Mode::Recording { .. }) {
                    self.mode = Mode::Saving;
                    let finish = Task::perform(recorder::finish(self.settings.folder.clone(), self.settings.container), |r| {
                        app_action(Message::Saved(r))
                    });
                    return Task::batch([hide_tray(), finish]);
                }
            }
            Message::Checked(Ok(())) | Message::Done => {}

            Message::Probed(result) => {
                let note = &mut self.note;
                if let Mode::Editor(ed) = &mut self.mode {
                    match result {
                        Ok(mut info) => {
                            if let Some((w, h)) = ed.area {
                                info.fit_preview(w, h);
                            }
                            ed.project = Project::new(info.duration);
                            ed.info = Some(info);
                            let bg = ed.update_background();
                            return Task::batch([bg, ed.request_frame(0.0)]);
                        }
                        Err(e) => *note = Some(e),
                    }
                }
            }
            Message::FrameLoaded(at, px) => {
                if let Some(ed) = self.editor() {
                    ed.loading_frame = false;
                    if !ed.playing {
                        if let Some(px) = px {
                            ed.src = Some(px);
                            let _ = at;
                            ed.rerender();
                        }
                        if let Some(t) = ed.wanted.take() {
                            return ed.request_frame(t);
                        }
                    }
                }
            }
            Message::PlayPause => {
                if let Some(ed) = self.editor() {
                    if ed.info.is_none() || ed.export.is_some() {
                        return Task::none();
                    }
                    if ed.playing {
                        ed.playing = false;
                        return ed.request_frame(ed.pos);
                    }
                    if ed.pos >= ed.project.end - 0.05 || ed.pos < ed.project.start {
                        ed.pos = ed.project.start;
                    }
                    ed.selected = None;
                    ed.play_from = ed.pos;
                    ed.run += 1;
                    ed.playing = true;
                }
            }
            Message::Play(event) => {
                if let Some(ed) = self.editor() {
                    if !ed.playing {
                        return Task::none();
                    }
                    match event {
                        PlayEvent::Frame { pixels, at } => {
                            if let Some(i) = &ed.info {
                                ed.frame = Some(Handle::from_rgba(i.pre_w, i.pre_h, pixels));
                            }
                            ed.pos = at.min(ed.project.end);
                        }
                        PlayEvent::Ended => {
                            ed.playing = false;
                            ed.pos = ed.project.end;
                            return ed.request_frame(ed.pos);
                        }
                    }
                }
            }
            Message::Timeline(edit) => {
                if let Some(ed) = self.editor() {
                    let dur = ed.duration();
                    match edit {
                        Edit::Seek(t) => return ed.seek(t),
                        Edit::SeekDeselect(t) => {
                            ed.selected = None;
                            return ed.seek(t);
                        }
                        Edit::TrimStart(t) => {
                            ed.project.start = t.clamp(0.0, ed.project.end - 0.2);
                            return ed.seek(ed.project.start);
                        }
                        Edit::TrimEnd(t) => {
                            ed.project.end = t.clamp(ed.project.start + 0.2, dur);
                            return ed.seek(ed.project.end);
                        }
                        Edit::Select(i) => {
                            ed.selected = i;
                            ed.playing = false;
                            if let Some(z) = i.and_then(|i| ed.project.zooms.get(i)) {
                                let mid = (z.start + z.end) / 2.0;
                                return ed.seek(mid);
                            }
                            ed.rerender();
                        }
                        Edit::ZoomSpan(i, s, e) => {
                            if i < ed.project.zooms.len() {
                                ed.project.set_zoom_span(i, s, e, dur);
                                // While a zoom is selected the preview shows
                                // the whole frame, which moving the zoom does
                                // not change: skip the redraw so dragging
                                // stays smooth.
                                if ed.selected.is_none() {
                                    return ed.edited();
                                }
                                ed.playing = false;
                            }
                        }
                        Edit::AddZoom(t) => {
                            ed.selected = ed.project.add_zoom(t, dur);
                            if ed.selected.is_some() {
                                return Task::batch([ed.edited(), ed.seek(t)]);
                            }
                        }
                    }
                }
            }
            Message::AddZoomHere => {
                if let Some(ed) = self.editor() {
                    let dur = ed.duration();
                    let t = ed.pos;
                    ed.playing = false;
                    ed.selected = ed.project.add_zoom(t, dur);
                    if ed.selected.is_none() {
                        self.note = Some("No room for a zoom here. Move the playhead to a free spot.".into());
                    } else if let Some(ed) = self.editor() {
                        return ed.edited();
                    }
                }
            }
            Message::DeleteZoom => {
                if let Some(ed) = self.editor() {
                    if let Some(i) = ed.selected.take() {
                        if i < ed.project.zooms.len() {
                            ed.project.zooms.remove(i);
                        }
                        return ed.edited();
                    }
                }
            }
            Message::ZoomScale(s) => {
                if let Some(ed) = self.editor() {
                    if let Some(z) = ed.selected.and_then(|i| ed.project.zooms.get_mut(i)) {
                        z.scale = s;
                        return ed.edited();
                    }
                }
            }
            Message::Focus(SetFocus(x, y)) => {
                if let Some(ed) = self.editor() {
                    if let Some(z) = ed.selected.and_then(|i| ed.project.zooms.get_mut(i)) {
                        z.cx = x;
                        z.cy = y;
                        return ed.edited();
                    }
                }
            }
            Message::SetFill(index) => {
                let fill = self.swatches.get(index).map(|s| s.fill.clone());
                if let (Some(fill), Some(ed)) = (fill, self.editor()) {
                    ed.project.bg.fill = fill;
                    return ed.edited();
                }
            }
            Message::Padding(v) => {
                if let Some(ed) = self.editor() {
                    ed.project.bg.padding = v;
                    return ed.edited();
                }
            }
            Message::Radius(v) => {
                if let Some(ed) = self.editor() {
                    ed.project.bg.radius = v;
                    return ed.edited();
                }
            }
            Message::Shadow(v) => {
                if let Some(ed) = self.editor() {
                    ed.project.bg.shadow = v;
                    return ed.edited();
                }
            }
            Message::WallpaperLoaded(path, px) => {
                if let Some(ed) = self.editor() {
                    if let Some(px) = px {
                        ed.wallpapers.insert(path, px);
                        ed.bg_key = 0;
                        return ed.edited();
                    }
                }
            }
            Message::ThumbLoaded(index, px) => {
                if let (Some(s), Some(px)) = (self.swatches.get_mut(index), px) {
                    s.thumb = Some(Handle::from_rgba(THUMB.0, THUMB.1, (*px).clone()));
                }
            }
            Message::SetFormat(i) => {
                if i < Format::ALL.len() {
                    self.settings.export = i;
                    self.settings.save();
                }
            }
            Message::ToggleSettings => {
                if let Some(id) = self.preferences {
                    return cosmic::iced::window::close(id);
                }
                let (id, open) = cosmic::iced::window::open(cosmic::iced::window::Settings {
                    size: PREFERENCES,
                    min_size: Some(Size::new(420.0, 320.0)),
                    decorations: false,
                    ..Default::default()
                });
                self.preferences = Some(id);
                let title = self.set_window_title("Preferences".into(), id);
                return Task::batch([open.map(|_| app_action(Message::Done)), title]);
            }
            Message::DragPreferences => {
                if let Some(id) = self.preferences {
                    return cosmic::iced::window::drag(id);
                }
            }
            Message::WindowClosed(id) => {
                if self.preferences == Some(id) {
                    self.preferences = None;
                }
            }
            Message::SetFrameRate(i) => {
                if let Some(f) = files::FRAME_RATES.get(i) {
                    self.settings.fps = *f;
                    self.settings.save();
                }
            }
            Message::SetQuality(i) => {
                if let Some(q) = files::Quality::ALL.get(i) {
                    self.settings.quality = *q;
                    self.settings.save();
                }
            }
            Message::SetCursor(on) => {
                self.settings.cursor = on;
                self.settings.save();
            }
            Message::SetContainer(i) => {
                if let Some(c) = files::CONTAINERS.get(i) {
                    self.settings.container = c;
                    self.settings.save();
                }
            }
            Message::Export => {
                let format = self.settings.export;
                let export_dir = self.export_dir.clone();
                if let Some(ed) = self.editor() {
                    if ed.export.is_some() {
                        return Task::none();
                    }
                    let Some(info) = ed.info.clone() else {
                        return Task::none();
                    };
                    let _ = info;
                    ed.playing = false;
                    // Ask where to save it, starting next to the last export
                    // (or the recording) with the recording's name.
                    let f = Format::ALL[format];
                    let folder = export_dir
                        .or_else(|| ed.path.parent().map(PathBuf::from))
                        .unwrap_or_else(media::videos_dir);
                    let name = format!("{}{}.{}", ed.name.trim(), f.suffix(), f.ext());
                    let title = format!("Export {}", Format::LABELS[format]);
                    return Task::perform(files::pick_save(title, name, folder, f.ext()), |p| {
                        app_action(Message::ExportTo(p))
                    });
                }
            }
            Message::ExportTo(out) => {
                let format = self.settings.export;
                let opts = self.export_options();
                let Some(out) = out else { return Task::none() };
                self.export_dir = out.parent().map(PathBuf::from);
                if let Some(ed) = self.editor() {
                    let Some(info) = ed.info.clone() else {
                        return Task::none();
                    };
                    if ed.export.is_some() || out == ed.path {
                        if out == ed.path {
                            self.note = Some("Choose another name: that is the recording itself".into());
                        }
                        return Task::none();
                    }
                    ed.playing = false;
                    ed.export = Some(0.0);
                    let stream = media::export(ed.path.clone(), ed.project.clone(), info, Format::ALL[format], out, opts);
                    self.note = None;
                    return Task::run(stream, |e| app_action(Message::Exported(e)));
                }
            }
            Message::Exported(event) => {
                let mut note = None;
                if let Some(ed) = self.editor() {
                    match event {
                        ExportEvent::Progress(p) => ed.export = Some(p),
                        ExportEvent::Done(result) => {
                            ed.export = None;
                            note = Some(match result {
                                Ok(path) => format!(
                                    "Exported to {} as \u{201c}{}\u{201d}",
                                    files::folder_label(path.parent().unwrap_or(&path)),
                                    short_name(&path)
                                ),
                                Err(e) => e,
                            });
                        }
                    }
                }
                if note.is_some() {
                    self.note = note;
                }
            }
            Message::SystemSound(on) => {
                self.settings.audio.system = on;
                self.settings.save();
            }
            Message::Microphone(on) => {
                self.settings.audio.mic = on;
                self.settings.save();
            }
            Message::ChooseFolder => {
                let start = self.settings.folder.clone();
                return Task::perform(files::pick_folder("Save recordings in".into(), start), |p| {
                    app_action(Message::FolderChosen(p))
                });
            }
            Message::FolderChosen(Some(dir)) => {
                self.settings.folder = dir;
                self.settings.save();
            }
            Message::FolderChosen(None) => {}
            Message::NameInput(text) => {
                if let Some(ed) = self.editor() {
                    ed.name = text;
                }
            }
            Message::Rename => {
                let Some(ed) = self.editor() else { return Task::none() };
                if ed.name.trim() == files::stem(&ed.path) {
                    return Task::none();
                }
                match files::valid_name(&ed.name) {
                    Ok(name) => {
                        let ext = ed.path.extension().map(|e| e.to_string_lossy().into_owned());
                        let file = match ext {
                            Some(e) => format!("{name}.{e}"),
                            None => name.to_string(),
                        };
                        let to = ed.path.with_file_name(file);
                        return Task::perform(files::move_file(ed.path.clone(), to), |r| {
                            app_action(Message::Moved(r))
                        });
                    }
                    Err(e) => {
                        ed.name = files::stem(&ed.path);
                        self.note = Some(e);
                    }
                }
            }
            Message::MoveRecording => {
                if let Some(ed) = self.editor() {
                    let start = ed.path.parent().map(PathBuf::from).unwrap_or_else(media::videos_dir);
                    return Task::perform(files::pick_folder("Move recording to".into(), start), |p| {
                        app_action(Message::MoveTo(p))
                    });
                }
            }
            Message::MoveTo(Some(dir)) => {
                if let Some(ed) = self.editor() {
                    let Some(name) = ed.path.file_name() else { return Task::none() };
                    let to = dir.join(name);
                    return Task::perform(files::move_file(ed.path.clone(), to), |r| {
                        app_action(Message::Moved(r))
                    });
                }
            }
            Message::MoveTo(None) => {}
            Message::Moved(result) => {
                let mut note = None;
                if let Some(ed) = self.editor() {
                    match result {
                        Ok(path) => {
                            note = Some(format!(
                                "Recording is now \u{201c}{}\u{201d} in {}",
                                short_name(&path),
                                files::folder_label(path.parent().unwrap_or(&path))
                            ));
                            ed.name = files::stem(&path);
                            ed.path = path;
                            // Playback reopens the file under its new name.
                            if ed.playing {
                                ed.play_from = ed.pos;
                                ed.run += 1;
                            }
                        }
                        Err(e) => {
                            ed.name = files::stem(&ed.path);
                            note = Some(e);
                        }
                    }
                }
                self.note = note;
            }
            Message::PreviewArea(size) => {
                let scale = self.core.scale_factor();
                let area = (
                    (size.width as f64 * scale as f64).floor() as u32,
                    (size.height as f64 * scale as f64).floor() as u32,
                );
                if let Some(ed) = self.editor() {
                    if ed.area == Some(area) {
                        return Task::none();
                    }
                    ed.area = Some(area);
                    if let Some(info) = &mut ed.info {
                        if info.fit_preview(area.0, area.1) {
                            // Redraw everything at the new size.
                            ed.wallpapers.clear();
                            ed.bg_key = 0;
                            return ed.edited();
                        }
                    }
                }
            }
            Message::OpenFolder(dir) => {
                let _ = std::process::Command::new("xdg-open")
                    .arg(dir)
                    .spawn();
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let keys = event::listen_with(|event, status, _window| match event {
            Event::Keyboard(cosmic::iced::keyboard::Event::KeyPressed { key, .. })
                if status == event::Status::Ignored =>
            {
                match key {
                    Key::Character(c) if c.as_str() == " " => Some(Message::PlayPause),
                    Key::Named(Named::Delete | Named::Backspace) => Some(Message::DeleteZoom),
                    Key::Named(Named::Enter) => Some(Message::StartArea),
                    Key::Named(Named::Escape) => Some(Message::CancelArea),
                    _ => None,
                }
            }
            _ => None,
        });
        let extra = match &self.mode {
            Mode::Recording { paused: false, .. } => {
                cosmic::iced::time::every(Duration::from_millis(250)).map(|_| Message::Tick)
            }
            Mode::Editor(ed) if ed.playing => match &ed.info {
                Some(info) => Subscription::run_with(
                    Playback {
                        run: ed.run,
                        path: ed.path.clone(),
                        from: ed.play_from,
                        info: info.clone(),
                        project: ed.project.clone(),
                        background: ed.background.clone(),
                    },
                    media::play,
                )
                .map(Message::Play),
                None => Subscription::none(),
            },
            _ => Subscription::none(),
        };
        let tray = Subscription::run(tray::actions).map(Message::Tray);
        Subscription::batch([keys, extra, tray])
    }

    fn view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::active().cosmic().spacing;
        let note = self.note.as_deref().map(|n| widget::text::caption(n.to_string()));

        let body: Element<Message> = match &self.mode {
            Mode::Picking { shown, w, h, area, .. } => return self.picking_view(shown, *w, *h, *area),
            Mode::Idle | Mode::Choosing => {
                let idle = matches!(self.mode, Mode::Idle);
                let button = widget::button::suggested("Record screen")
                    .leading_icon(widget::icon::from_name("media-record-symbolic"))
                    .on_press_maybe(idle.then_some(Message::Record));
                let area_button = widget::button::standard("Record area")
                    .leading_icon(widget::icon::from_name("edit-select-all-symbolic"))
                    .on_press_maybe(idle.then_some(Message::RecordArea));
                let mut col = widget::column::with_children(vec![
                    widget::text::title3("Screen Recorder").into(),
                    widget::text::body("Pick a screen, a window or an area, record, then edit the clip.").into(),
                    widget::row::with_children(vec![button.into(), area_button.into()])
                        .spacing(spacing.space_s)
                        .into(),
                    widget::row::with_children(vec![
                        widget::checkbox(self.settings.audio.system)
                            .label("System sound")
                            .on_toggle(Message::SystemSound)
                            .into(),
                        widget::checkbox(self.settings.audio.mic)
                            .label("Microphone")
                            .on_toggle(Message::Microphone)
                            .into(),
                    ])
                    .spacing(spacing.space_m)
                    .into(),
                ])
                .spacing(spacing.space_s)
                .align_x(Alignment::Center);
                if let Some(n) = note {
                    col = col.push(n);
                }
                col = col.push(
                    widget::row::with_children(vec![
                        widget::text::body(format!(
                            "Save to: {}",
                            files::folder_label(&self.settings.folder)
                        ))
                        .into(),
                        widget::button::text("Change\u{2026}")
                            .on_press_maybe(matches!(self.mode, Mode::Idle).then_some(Message::ChooseFolder))
                            .into(),
                        widget::button::text("Open")
                            .on_press(Message::OpenFolder(self.settings.folder.clone()))
                            .into(),
                        widget::button::text("Preferences")
                            .on_press(Message::ToggleSettings)
                            .into(),
                    ])
                    .spacing(spacing.space_xs)
                    .align_y(Alignment::Center),
                );
                widget::container(col).center(Length::Fill).into()
            }
            Mode::Recording {
                paused,
                busy,
                before,
                since,
            } => {
                let elapsed = *before + since.map(|t| t.elapsed()).unwrap_or_default();
                let label = if *paused { "Paused" } else { "Recording" };
                let toggle = if *paused {
                    widget::button::standard("Resume")
                        .leading_icon(widget::icon::from_name("media-record-symbolic"))
                        .on_press_maybe((!busy).then_some(Message::Resume))
                } else {
                    widget::button::standard("Pause")
                        .leading_icon(widget::icon::from_name("media-playback-pause-symbolic"))
                        .on_press_maybe((!busy).then_some(Message::Pause))
                };
                let stop = widget::button::suggested("Stop and edit")
                    .leading_icon(widget::icon::from_name("media-playback-stop-symbolic"))
                    .on_press_maybe((!busy).then_some(Message::Stop));
                let secs = elapsed.as_secs();
                let mut col = widget::column::with_children(vec![
                    widget::text::body(label).into(),
                    widget::text::title1(format!("{}:{:02}", secs / 60, secs % 60)).into(),
                    widget::row::with_children(vec![toggle.into(), stop.into()])
                        .spacing(spacing.space_s)
                        .into(),
                    widget::button::text("Discard")
                        .on_press_maybe((!busy).then_some(Message::Discard))
                        .into(),
                ])
                .spacing(spacing.space_s)
                .align_x(Alignment::Center);
                if let Some(n) = note {
                    col = col.push(n);
                }
                widget::container(col).center(Length::Fill).into()
            }
            Mode::Saving => widget::container(widget::text::body("Saving\u{2026}"))
                .center(Length::Fill)
                .into(),
            Mode::Editor(ed) => self.editor_view(ed, note),
        };

        widget::container(body)
            .padding([0, spacing.space_m, spacing.space_s, spacing.space_m])
            .into()
    }
}

impl App {
    /// A still of the chosen screen to drag the recording area on.
    fn picking_view(&self, shown: &Handle, w: u32, h: u32, area: Option<Area>) -> Element<'_, Message> {
        let spacing = cosmic::theme::active().cosmic().spacing;
        let ready = area.is_some_and(|a| a.usable());
        let hint = if ready {
            "Press Enter or Record to start. Drag again to change the area."
        } else {
            "Drag to choose the area to record. Esc cancels."
        };
        let bar = widget::container(
            widget::row::with_children(vec![
                widget::text::body(hint).into(),
                widget::button::standard("Cancel").on_press(Message::CancelArea).into(),
                widget::button::suggested("Record")
                    .leading_icon(widget::icon::from_name("media-record-symbolic"))
                    .on_press_maybe(ready.then_some(Message::StartArea))
                    .into(),
            ])
            .spacing(spacing.space_s)
            .align_y(Alignment::Center),
        )
        .padding(spacing.space_s)
        .class(cosmic::theme::Container::Dialog(true));
        let picker = canvas(AreaPicker {
            frame_w: w as f32,
            frame_h: h as f32,
            area,
        })
        .width(Length::Fill)
        .height(Length::Fill);
        let bar = widget::container(bar)
            .width(Length::Fill)
            .align_x(Alignment::Center)
            .padding(spacing.space_m);
        // Once `shown` matches the window's pixels this draws it 1:1.
        let still = widget::image(shown.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(cosmic::iced::ContentFit::Contain)
            .filter_method(cosmic::iced::widget::image::FilterMethod::Nearest);
        let stack = Stack::new()
            .push(still)
            .push(picker)
            .push(bar)
            .width(Length::Fill)
            .height(Length::Fill);
        cosmic::iced::widget::sensor(stack)
            .on_show(Message::PickerSize)
            .on_resize(Message::PickerSize)
            .into()
    }

    fn editor_view<'a>(
        &'a self,
        ed: &'a Editor,
        note: Option<widget::Text<'a, cosmic::Theme>>,
    ) -> Element<'a, Message> {
        let spacing = cosmic::theme::active().cosmic().spacing;
        let Some(info) = &ed.info else {
            let mut col =
                widget::column::with_children(vec![widget::text::body("Loading\u{2026}").into()])
                    .align_x(Alignment::Center);
            if let Some(n) = note {
                col = col.push(n);
            }
            return widget::container(col).center(Length::Fill).into();
        };

        // Preview, with the zoom-area picker on top while a zoom is selected.
        let picture: Element<Message> = match &ed.frame {
            // Drawn at the exact pixel size it covers, so shown 1:1.
            Some(h) => widget::image(h.clone())
                .width(Length::Fill)
                .height(Length::Fill)
                .content_fit(cosmic::iced::ContentFit::ScaleDown)
                .into(),
            None => widget::Space::new().width(Length::Fill).height(Length::Fill).into(),
        };
        let mut preview = Stack::new().push(picture);
        if let Some(z) = ed.selected.and_then(|i| ed.project.zooms.get(i)) {
            if !ed.playing {
                let layout = render::layout(&ed.project.bg, info.pre_w, info.pre_h, info.src_w, info.src_h);
                preview = preview.push(
                    canvas(FocusBox {
                        frame_w: info.pre_w as f32,
                        frame_h: info.pre_h as f32,
                        layout,
                        scale: z.scale,
                        cx: z.cx,
                        cy: z.cy,
                    })
                    .width(Length::Fill)
                    .height(Length::Fill),
                );
            }
        }
        let preview = cosmic::iced::widget::sensor(preview.width(Length::Fill).height(Length::Fill))
            .on_show(Message::PreviewArea)
            .on_resize(Message::PreviewArea);
        let preview = widget::container(preview)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(spacing.space_xs)
            .class(cosmic::theme::Container::Card);

        let sidebar = widget::container(widget::scrollable(self.sidebar(ed)))
            .width(Length::Fixed(272.0))
            .height(Length::Fill);

        let top = widget::row::with_children(vec![preview.into(), sidebar.into()])
            .spacing(spacing.space_s)
            .height(Length::Fill);

        let play = widget::button::icon(widget::icon::from_name(if ed.playing {
            "media-playback-pause-symbolic"
        } else {
            "media-playback-start-symbolic"
        }))
        .on_press(Message::PlayPause);
        let times = widget::text::body(format!(
            "{} / {}   \u{b7}   clip {}",
            clock(ed.pos),
            clock(info.duration),
            clock(ed.project.end - ed.project.start)
        ));
        let export: Element<Message> = match ed.export {
            Some(p) => widget::row::with_children(vec![
                widget::text::caption(format!("Exporting {:.0}%", p * 100.0)).into(),
                widget::container(widget::progress_bar::determinate_linear(p))
                    .width(Length::Fixed(140.0))
                    .into(),
            ])
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .into(),
            None => widget::row::with_children(vec![
                widget::dropdown(&Format::LABELS[..], Some(self.settings.export), Message::SetFormat).into(),
                widget::button::suggested("Export")
                    .leading_icon(widget::icon::from_name("document-save-symbolic"))
                    .on_press(Message::Export)
                    .into(),
            ])
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .into(),
        };
        let transport = widget::row::with_children(vec![
            play.into(),
            times.into(),
            widget::Space::new().width(Length::Fill).into(),
            widget::button::standard("Add zoom")
                .leading_icon(widget::icon::from_name("zoom-in-symbolic"))
                .on_press(Message::AddZoomHere)
                .into(),
            export,
        ])
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center);

        let timeline = canvas(Timeline {
            duration: info.duration,
            pos: ed.pos,
            start: ed.project.start,
            end: ed.project.end,
            zooms: &ed.project.zooms,
            selected: ed.selected,
        })
        .width(Length::Fill)
        .height(Length::Fixed(timeline::HEIGHT));

        let mut footer = widget::row::with_children(Vec::new())
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center);
        if let Some(n) = note {
            footer = footer.push(n);
        }
        footer = footer
            .push(widget::Space::new().width(Length::Fill))
            .push(
                widget::button::text("Open folder").on_press(Message::OpenFolder(
                    ed.path.parent().map(PathBuf::from).unwrap_or_else(media::videos_dir),
                )),
            )
            .push(widget::button::text("New recording").on_press(Message::NewRecording));

        widget::column::with_children(vec![
            top.into(),
            transport.into(),
            timeline.into(),
            footer.into(),
        ])
        .spacing(spacing.space_xs)
        .into()
    }

    fn sidebar<'a>(&'a self, ed: &'a Editor) -> Element<'a, Message> {
        let spacing = cosmic::theme::active().cosmic().spacing;
        let mut col = widget::column::with_children(Vec::new()).spacing(spacing.space_xs);

        // The recording's name and folder.
        let ext = ed
            .path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        col = col
            .push(widget::text::heading("File"))
            .push(
                widget::row::with_children(vec![
                    widget::text_input("Name", ed.name.as_str())
                        .on_input(Message::NameInput)
                        .on_submit(|_| Message::Rename)
                        .on_unfocus(Message::Rename)
                        .width(Length::Fill)
                        .into(),
                    widget::text::body(ext).into(),
                ])
                .spacing(spacing.space_xxs)
                .align_y(Alignment::Center),
            )
            .push(
                widget::row::with_children(vec![
                    widget::text::caption(format!(
                        "In {}",
                        files::folder_label(ed.path.parent().unwrap_or(&ed.path))
                    ))
                    .width(Length::Fill)
                    .into(),
                    widget::button::text("Move\u{2026}")
                        .on_press_maybe(ed.export.is_none().then_some(Message::MoveRecording))
                        .into(),
                ])
                .align_y(Alignment::Center),
            )
            .push(widget::Space::new().height(Length::Fixed(spacing.space_xs as f32)));

        // Zoom settings.
        col = col.push(widget::text::heading("Zoom"));
        match ed.selected.and_then(|i| ed.project.zooms.get(i)) {
            Some(z) => {
                col = col
                    .push(widget::text::caption(
                        "Drag the box on the video to choose where to zoom.",
                    ))
                    .push(widget::text::body(format!("Amount  {:.1}\u{d7}", z.scale)))
                    .push(
                        widget::slider(1.2..=3.5, z.scale, Message::ZoomScale)
                            .step(0.1f32),
                    )
                    .push(
                        widget::button::destructive("Remove zoom")
                            .on_press(Message::DeleteZoom),
                    );
            }
            None => {
                col = col.push(widget::text::caption(
                    "Click a zoom on the timeline to edit it. To add one, double-click the zoom track or press Add zoom.",
                ));
            }
        }

        // Background settings.
        col = col.push(widget::Space::new().height(Length::Fixed(spacing.space_xs as f32)));
        col = col.push(widget::text::heading("Background"));
        let current = &ed.project.bg.fill;
        let cells: Vec<Element<Message>> = self
            .swatches
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let inner: Element<Message> = match &s.thumb {
                    Some(h) => widget::image(h.clone())
                        .width(Length::Fixed(THUMB.0 as f32 - 8.0))
                        .height(Length::Fixed(THUMB.1 as f32 - 4.0))
                        .border_radius([4.0; 4])
                        .into(),
                    None if matches!(s.fill, Fill::None) => widget::container(widget::text::caption("None"))
                        .center_x(Length::Fixed(THUMB.0 as f32 - 8.0))
                        .center_y(Length::Fixed(THUMB.1 as f32 - 4.0))
                        .into(),
                    None => widget::Space::new()
                        .width(Length::Fixed(THUMB.0 as f32 - 8.0))
                        .height(Length::Fixed(THUMB.1 as f32 - 4.0))
                        .into(),
                };
                // The selected one gets an accent ring around (not under)
                // the picture.
                widget::button::custom(inner)
                    .padding(3)
                    .class(cosmic::theme::Button::Image)
                    .selected(*current == s.fill)
                    .on_press(Message::SetFill(i))
                    .into()
            })
            .collect();
        let mut grid = widget::column::with_children(Vec::new()).spacing(4);
        let mut cells = cells.into_iter().peekable();
        while cells.peek().is_some() {
            let row: Vec<Element<Message>> = cells.by_ref().take(4).collect();
            grid = grid.push(widget::row::with_children(row).spacing(4));
        }
        col = col.push(grid);

        let bg = &ed.project.bg;
        let enabled = !bg.is_none();
        if enabled {
            col = col
                .push(widget::text::body("Padding"))
                .push(widget::slider(0.0..=0.2, bg.padding, Message::Padding).step(0.005f32))
                .push(widget::text::body("Rounded corners"))
                .push(widget::slider(0.0..=0.08, bg.radius, Message::Radius).step(0.002f32))
                .push(
                    widget::row::with_children(vec![
                        widget::text::body("Shadow").into(),
                        widget::Space::new().width(Length::Fill).into(),
                        widget::toggler(bg.shadow).on_toggle(Message::Shadow).into(),
                    ])
                    .align_y(Alignment::Center),
                );
        } else {
            col = col.push(widget::text::caption(
                "Pick a colour or wallpaper to frame the video with padding, rounded corners and a shadow.",
            ));
        }
        col.padding([0, spacing.space_s, 0, 0]).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic::iced::futures::StreamExt;

    /// Renders sample frames and exports a short clip with a zoom and a
    /// background, timing both. Set RECORDER_TEST_VIDEO to a video file.
    #[test]
    fn render_and_export() {
        let Ok(video) = std::env::var("RECORDER_TEST_VIDEO") else {
            return;
        };
        let out_dir = PathBuf::from(std::env::var("RECORDER_TEST_OUT").unwrap());
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let info = media::probe(PathBuf::from(&video)).await.unwrap();
            let (w, h) = (info.src_w, info.src_h);
            let mut project = Project::new(info.duration);
            project.bg.fill = Fill::Gradient(GRADIENTS[0].0, GRADIENTS[0].1);
            project.zooms.push(project::Zoom { start: 2.0, end: 6.0, scale: 2.0, cx: 0.8, cy: 0.3 });
            project.end = 8.0;

            let src = vec![128u8; render::Yuv::size(w, h)];
            let bg = render::draw_background(&project.bg, w, h, w, h, None);
            let mut out = vec![0u8; render::Yuv::size(w, h)];
            let t = Instant::now();
            for i in 0..30 {
                render::render(&src, w, h, &bg, &project.bg, project.camera(2.0 + i as f64 * 0.05), w, h, &mut out);
            }
            eprintln!("render {w}x{h}: {:.1} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / 30.0);

            // Still frames at a few times, for a visual check.
            for at in [1.0, 2.35, 4.0] {
                let frame = media::frame_at(PathBuf::from(&video), at, info.clone()).await.unwrap();
                let pbg = render::draw_background(&project.bg, info.pre_w, info.pre_h, w, h, None);
                let mut yuv = vec![0u8; render::Yuv::size(info.pre_w, info.pre_h)];
                render::render(&frame, info.dec_w, info.dec_h, &pbg, &project.bg, project.camera(at), info.pre_w, info.pre_h, &mut yuv);
                let px = render::yuv_to_rgba(&yuv, info.pre_w, info.pre_h);
                let path = out_dir.join(format!("frame-{at}.rgba"));
                std::fs::write(&path, &px).unwrap();
            }

            let t = Instant::now();
            let mut stream = std::pin::pin!(media::export(PathBuf::from(&video), project.clone(), info.clone(), Format::FullHd, media::new_output_path(&PathBuf::from(&out_dir), "Clip", " 1080p", "mp4"), media::ExportOptions::default()));
            while let Some(ev) = stream.next().await {
                if let ExportEvent::Done(r) = ev {
                    let p = r.unwrap();
                    eprintln!("export 8s clip: {:.1} s -> {}", t.elapsed().as_secs_f64(), p.display());
                    std::fs::rename(&p, out_dir.join("export.mp4")).unwrap();
                }
            }
        });
    }

    /// Plays the video the way the editor does and reports how fast frames
    /// arrive. Set RECORDER_TEST_VIDEO (and RECORDER_TEST_OUT for frames).
    #[test]
    fn playback() {
        let Ok(video) = std::env::var("RECORDER_TEST_VIDEO") else {
            return;
        };
        let out_dir = std::env::var("RECORDER_TEST_OUT").ok().map(PathBuf::from);
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let mut info = media::probe(PathBuf::from(&video)).await.unwrap();
            // About the room the preview has in a maximised 1366×768 window.
            info.fit_preview(1060, 600);
            for (label, from, gradient) in [("start", 0.0, false), ("middle", info.duration / 2.0, true)] {
                let mut project = Project::new(info.duration);
                if gradient {
                    project.bg.fill = Fill::Gradient(GRADIENTS[0].0, GRADIENTS[0].1);
                }
                let background = Arc::new(render::draw_background(
                    &project.bg, info.pre_w, info.pre_h, info.src_w, info.src_h, None,
                ));
                let p = Playback { run: 1, path: PathBuf::from(&video), from, info: info.clone(), project, background };
                let t = Instant::now();
                let mut stream = std::pin::pin!(media::play(&p));
                let (mut n, mut first, mut changes, mut last_at) = (0, None, 0, 0.0);
                let mut prev: Option<Vec<u8>> = None;
                while t.elapsed().as_secs_f64() < 4.0 {
                    let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(500), stream.next()).await else {
                        continue;
                    };
                    let PlayEvent::Frame { pixels, at } = ev else { break };
                    first.get_or_insert(t.elapsed().as_secs_f64());
                    if prev.as_ref().is_some_and(|q| *q != pixels) {
                        changes += 1;
                    }
                    if let Some(d) = &out_dir {
                        if n % 30 == 0 {
                            std::fs::write(d.join(format!("{label}-{n:03}.rgba")), &pixels).unwrap();
                        }
                    }
                    prev = Some(pixels);
                    last_at = at;
                    n += 1;
                }
                eprintln!(
                    "{label} (from {from:.1}s): first frame after {:.2}s, {n} frames in 4s, {changes} changed, video time {:.2}s -> {last_at:.2}s",
                    first.unwrap_or(f64::NAN), from
                );
            }
            eprintln!("preview size {}x{}", info.pre_w, info.pre_h);
        });
    }

    /// Exports a short clip in every format. Set RECORDER_TEST_VIDEO and
    /// RECORDER_TEST_OUT.
    #[test]
    fn export_formats() {
        let (Ok(video), Ok(out_dir)) = (std::env::var("RECORDER_TEST_VIDEO"), std::env::var("RECORDER_TEST_OUT")) else {
            return;
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let info = media::probe(PathBuf::from(&video)).await.unwrap();
            let mut project = Project::new(info.duration);
            project.start = 10.0;
            project.end = 16.0;
            project.bg.fill = Fill::Gradient(GRADIENTS[0].0, GRADIENTS[0].1);
            project.zooms.push(project::Zoom { start: 11.0, end: 15.0, scale: 2.0, cx: 0.3, cy: 0.3 });
            let plain = Project { zooms: vec![], bg: project::Background { fill: Fill::None, ..project.bg.clone() }, ..project.clone() };
            let runs = Format::ALL.iter().map(|f| (*f, project.clone())).chain([(Format::Hd, plain)]);
            for (n, (format, project)) in runs.enumerate() {
                let t = Instant::now();
                let mut stream = std::pin::pin!(media::export(PathBuf::from(&video), project, info.clone(), format, media::new_output_path(&PathBuf::from(&out_dir), "Clip", format.suffix(), format.ext()), media::ExportOptions::default()));
                while let Some(ev) = stream.next().await {
                    if let ExportEvent::Done(r) = ev {
                        let p = r.unwrap();
                        let dest = PathBuf::from(&out_dir).join(format!("{n}-{}", p.file_name().unwrap().to_string_lossy()));
                        std::fs::rename(&p, &dest).unwrap();
                        eprintln!("{format:?}: {:.1}s -> {}", t.elapsed().as_secs_f64(), dest.display());
                    }
                }
            }
        });
    }
}
