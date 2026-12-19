//! A recording indicator in the panel's status area (StatusNotifierItem):
//! a red dot with the time recorded beside it. Clicking either opens a menu
//! with which display is recorded, Pause/Resume and Stop.
//!
//! COSMIC's status area draws each item as one square icon, with no text
//! label or tooltip. So the dot and the time are two items, shown side by
//! side in the order they are added. The time is an SVG file of block digits
//! given by path, which the panel tints with its own text colour.

use std::path::PathBuf;
use std::sync::{Mutex as StdMutex, OnceLock};

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::Stream;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, TrayMethods};
use tokio::sync::Mutex;

/// What was chosen in the indicator's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PauseResume,
    Stop,
    Show,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The red dot (a pause sign while paused).
    Dot,
    /// The time recorded.
    Time,
}

struct Indicator {
    part: Part,
    /// What is being recorded, e.g. "eDP-1".
    what: String,
    secs: u64,
    paused: bool,
    /// The SVG showing `secs`, for [`Part::Time`].
    time_icon: PathBuf,
    actions: UnboundedSender<Action>,
}

fn clock(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h{:02}", secs / 3600, secs / 60 % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// 3×5 block digits and a colon, one row per string, `#` = on.
fn glyph(c: char) -> [&'static str; 5] {
    match c {
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '1' => [".#.", "##.", ".#.", ".#.", "###"],
        '2' => ["###", "..#", "###", "#..", "###"],
        '3' => ["###", "..#", "###", "..#", "###"],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "###", "..#", "###"],
        '6' => ["###", "#..", "###", "#.#", "###"],
        '7' => ["###", "..#", "..#", "..#", "..#"],
        '8' => ["###", "#.#", "###", "#.#", "###"],
        '9' => ["###", "#.#", "###", "..#", "###"],
        'h' => ["#..", "#..", "###", "#.#", "#.#"],
        _ => [".", "#", ".", "#", "."],
    }
}

/// `text` as an SVG of block digits, in one colour so the panel can tint it.
fn time_svg(text: &str) -> String {
    let glyphs: Vec<[&str; 5]> = text.chars().map(glyph).collect();
    let width: usize = glyphs.iter().map(|g| g[0].len()).sum::<usize>() + glyphs.len() - 1;
    let mut rects = String::new();
    let mut x = 0;
    for g in &glyphs {
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    rects.push_str(&format!(r#"<rect x="{}" y="{row}" width="1" height="1"/>"#, x + col));
                }
            }
        }
        x += g[0].len() + 1;
    }
    // Square, with the text centred, since the panel draws icons square.
    let side = width.max(5) as f32;
    let y = (side - 5.0) / 2.0;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 {} {side} {side}" shape-rendering="crispEdges"><g fill="#bebebe">{rects}</g></svg>"##,
        -y
    )
}

/// A red dot, `size`×`size`, as ARGB32.
fn dot(size: i32) -> Icon {
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.34;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
            let a = ((r + 0.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
            data.extend_from_slice(&[a, 0xe0, 0x1b, 0x24]);
        }
    }
    Icon {
        width: size,
        height: size,
        data,
    }
}

impl ksni::Tray for Indicator {
    /// Clicking the icon opens the menu.
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        match self.part {
            Part::Dot => "cosmic-screen-recorder".into(),
            Part::Time => "cosmic-screen-recorder-time".into(),
        }
    }

    fn title(&self) -> String {
        "Screen Recorder".into()
    }

    fn icon_name(&self) -> String {
        match self.part {
            Part::Dot if self.paused => "media-playback-pause-symbolic".into(),
            Part::Dot => String::new(),
            Part::Time => self.time_icon.to_string_lossy().into_owned(),
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        match self.part {
            Part::Dot if !self.paused => vec![dot(64)],
            _ => Vec::new(),
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let state = if self.paused { "Paused" } else { "Recording" };
        vec![
            StandardItem {
                label: format!("{state} {} \u{2014} {}", self.what, clock(self.secs)),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: if self.paused { "Resume" } else { "Pause" }.into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.unbounded_send(Action::PauseResume);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Stop and edit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.unbounded_send(Action::Stop);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Show Screen Recorder".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.actions.unbounded_send(Action::Show);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

type Channel = (UnboundedSender<Action>, StdMutex<Option<UnboundedReceiver<Action>>>);

fn channel() -> &'static Channel {
    static CH: OnceLock<Channel> = OnceLock::new();
    CH.get_or_init(|| {
        let (tx, rx) = unbounded();
        (tx, StdMutex::new(Some(rx)))
    })
}

/// The dot and the time, while shown.
static HANDLES: Mutex<Vec<ksni::Handle<Indicator>>> = Mutex::const_new(Vec::new());

/// Where the time SVGs are written.
fn icon_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!("cosmic-screen-recorder-{}", std::process::id()))
}

/// Writes the SVG for `secs`. Each time gets its own file, since the panel
/// keeps an icon loaded from a path it has seen before.
fn write_time_icon(secs: u64) -> PathBuf {
    let dir = icon_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(format!("time-{secs}.svg"));
    let _ = std::fs::write(&path, time_svg(&clock(secs)));
    path
}

/// Shows the indicator for a recording of `what`. A missing status area is
/// not an error: the app works without the indicator.
pub async fn show(what: String) {
    hide().await;
    let mut handles = HANDLES.lock().await;
    // Added in this order, so the dot comes first.
    for part in [Part::Dot, Part::Time] {
        let indicator = Indicator {
            part,
            what: what.clone(),
            secs: 0,
            paused: false,
            time_icon: write_time_icon(0),
            actions: channel().0.clone(),
        };
        // The panel's status area may start later, so don't require it now.
        match indicator.assume_sni_available(true).spawn().await {
            Ok(h) => handles.push(h),
            Err(e) => {
                eprintln!("no panel indicator: {e}");
                return;
            }
        }
    }
}

/// Updates the time recorded and whether it is paused.
pub async fn update(secs: u64, paused: bool) {
    let handles = HANDLES.lock().await;
    if handles.is_empty() {
        return;
    }
    let icon = write_time_icon(secs);
    let mut old = None;
    for h in handles.iter() {
        let icon = icon.clone();
        let replaced = h
            .update(|t| {
                let changed = t.secs != secs || t.paused != paused;
                t.secs = secs;
                t.paused = paused;
                (t.part == Part::Time && changed && t.time_icon != icon)
                    .then(|| std::mem::replace(&mut t.time_icon, icon))
            })
            .await
            .flatten();
        old = old.or(replaced);
    }
    // The panel has the new file by now; give it a moment, then tidy up.
    if let Some(old) = old {
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            let _ = std::fs::remove_file(old);
        });
    }
}

pub async fn hide() {
    let handles = std::mem::take(&mut *HANDLES.lock().await);
    for h in handles {
        h.shutdown().await;
    }
    let _ = std::fs::remove_dir_all(icon_dir());
}

/// What is chosen in the indicator's menu. Can be taken once.
pub fn actions() -> impl Stream<Item = Action> {
    let rx = channel().1.lock().ok().and_then(|mut r| r.take());
    futures::stream::unfold(rx, |rx| async move {
        use futures::StreamExt;
        match rx {
            Some(mut rx) => rx.next().await.map(|a| (a, Some(rx))),
            None => futures::future::pending().await,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_is_square_block_digits() {
        let svg = time_svg("1:05");
        // 1 (3) + : (1) + 0 (3) + 5 (3) + 3 gaps = 13 wide.
        assert!(svg.contains(r#"viewBox="0 -4 13 13""#), "{svg}");
        assert_eq!(svg.matches("<rect").count(), 8 + 2 + 12 + 11);
    }

    /// Shows the indicator for 8 s, counting up. Set TRAY_TEST=1, or
    /// TRAY_TEST=paused.
    #[test]
    fn indicator() {
        let Ok(mode) = std::env::var("TRAY_TEST") else {
            return;
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            show("eDP-1".into()).await;
            for s in 0..8 {
                update(s * 37, mode == "paused").await;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            hide().await;
        });
    }
}
