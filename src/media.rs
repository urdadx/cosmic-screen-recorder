//! Decoding, playback and export, done with ffmpeg plus our own renderer.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use cosmic::iced::futures::{SinkExt, Stream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::project::Project;
use crate::render;

/// Frames are decoded and exported at this rate.
pub const FPS: f64 = 30.0;
/// Source frames for the preview are decoded at most this wide: full size
/// for screens up to 1080p, so zoomed-in previews stay sharp. The renderer
/// shrinks them smoothly for the unzoomed view.
const DECODE_MAX_WIDTH: u32 = 1920;
/// Preview size until the editor knows how much room it has.
const PREVIEW_DEFAULT_WIDTH: u32 = 960;
/// The preview is drawn at the size it is shown, up to this wide.
const PREVIEW_MAX_WIDTH: u32 = 2560;

#[derive(Debug, Clone)]
pub struct Info {
    pub duration: f64,
    /// Original size (made even).
    pub src_w: u32,
    pub src_h: u32,
    /// Size source frames are decoded at for the preview.
    pub dec_w: u32,
    pub dec_h: u32,
    /// Size of the rendered preview, matching the pixels it covers on
    /// screen so it is shown without being stretched.
    pub pre_w: u32,
    pub pre_h: u32,
    pub has_audio: bool,
}

impl Info {
    /// Sizes the preview to fill a `w`×`h` pixel area, keeping its shape.
    /// Returns whether the size changed.
    pub fn fit_preview(&mut self, w: u32, h: u32) -> bool {
        if w < 16 || h < 16 {
            return false;
        }
        let aspect = self.src_w as f64 / self.src_h as f64;
        let w = if w as f64 / h as f64 > aspect {
            (h as f64 * aspect) as u32
        } else {
            w
        };
        // Unlike fit(), this also enlarges small sources.
        let pw = (w.min(PREVIEW_MAX_WIDTH) & !1).max(2);
        let ph = (((pw as f64 / aspect).round() as u32) & !1).max(2);
        let changed = (pw, ph) != (self.pre_w, self.pre_h);
        (self.pre_w, self.pre_h) = (pw, ph);
        changed
    }
}

fn fit(w: u32, h: u32, max_w: u32) -> (u32, u32) {
    let nw = w.min(max_w) & !1;
    let nh = ((nw as f64 * h as f64 / w as f64).round() as u32).max(2) & !1;
    (nw.max(2), nh)
}

/// Reads the length and size of a video.
pub async fn probe(path: PathBuf) -> Result<Info, String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error"])
        .args(["-show_entries", "stream=codec_type,width,height:format=duration"])
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(&path)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |key: &str| -> Option<f64> {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")).and_then(|v| v.trim().parse().ok()))
    };
    let has_audio = text.lines().any(|l| l.trim() == "codec_type=audio");
    let (w, h) = (field("width").unwrap_or(0.0), field("height").unwrap_or(0.0));
    let duration = field("duration").unwrap_or(0.0);
    if w <= 0.0 || h <= 0.0 || duration <= 0.0 {
        return Err("Could not read the video".into());
    }
    let (src_w, src_h) = ((w as u32) & !1, (h as u32) & !1);
    let (dec_w, dec_h) = fit(src_w, src_h, DECODE_MAX_WIDTH);
    let (pre_w, pre_h) = fit(src_w, src_h, PREVIEW_DEFAULT_WIDTH);
    Ok(Info {
        duration,
        src_w,
        src_h,
        dec_w,
        dec_h,
        pre_w,
        pre_h,
        has_audio,
    })
}

fn decoder(
    path: &Path,
    from: f64,
    length: Option<f64>,
    frames: Option<u32>,
    fps: f64,
    w: u32,
    h: u32,
) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);
    cmd.args(["-ss", &format!("{from:.3}")]);
    if let Some(len) = length {
        cmd.args(["-t", &format!("{len:.3}")]);
    }
    cmd.arg("-i")
        .arg(path)
        .args(["-an", "-vf"])
        // Scale before fps: fps repeats frames to fill gaps, and repeats are
        // free after scaling but would each be scaled again before.
        .arg(format!("scale={w}:{h}:flags=bilinear,fps={fps}"));
    if let Some(n) = frames {
        cmd.args(["-frames:v", &n.to_string()]);
    }
    cmd.args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// Decodes the source frame at `at` seconds (YUV, at the preview decode size).
pub async fn frame_at(path: PathBuf, at: f64, info: Info) -> Option<Arc<Vec<u8>>> {
    let out = decoder(&path, at, None, Some(1), FPS, info.dec_w, info.dec_h)
        .output()
        .await
        .ok()?;
    let size = render::Yuv::size(info.dec_w, info.dec_h);
    (out.stdout.len() >= size).then(|| Arc::new(out.stdout[..size].to_vec()))
}

/// Loads an image scaled and cropped to cover `w`×`h`, as RGBA.
pub async fn load_image(path: PathBuf, w: u32, h: u32) -> Option<Arc<Vec<u8>>> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);
    let is_jpeg = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"));
    if is_jpeg && w <= 480 {
        // Decode JPEGs at 1/4 size: much faster for small previews.
        cmd.args(["-lowres", "2"]);
    }
    let out = cmd
        .arg("-i")
        .arg(&path)
        .args(["-frames:v", "1", "-vf"])
        .arg(format!(
            "scale={w}:{h}:force_original_aspect_ratio=increase:flags=bicubic,crop={w}:{h}"
        ))
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .await
        .ok()?;
    let size = (w * h * 4) as usize;
    (out.stdout.len() >= size).then(|| Arc::new(out.stdout[..size].to_vec()))
}

/// Small wallpaper previews, loaded one at a time and kept on disk so they
/// appear instantly next time.
pub fn load_thumbs(paths: Vec<(usize, PathBuf)>, w: u32, h: u32) -> impl Stream<Item = (usize, Option<Arc<Vec<u8>>>)> {
    cosmic::iced::stream::channel(4, async move |mut tx| {
        let cache = cache_dir().join("thumbs");
        let _ = std::fs::create_dir_all(&cache);
        for (index, path) in paths {
            let stamp = std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (path.clone(), stamp, w, h).hash(&mut hasher);
            let file = cache.join(format!("{:016x}.rgba", hasher.finish()));
            let size = (w * h * 4) as usize;
            let px = match std::fs::read(&file) {
                Ok(v) if v.len() == size => Some(Arc::new(v)),
                _ => {
                    let px = load_image(path, w, h).await;
                    if let Some(px) = &px {
                        let _ = std::fs::write(&file, px.as_slice());
                    }
                    px
                }
            };
            if tx.send((index, px)).await.is_err() {
                return;
            }
        }
    })
}

/// ~/.cache/cosmic-screen-recorder
pub fn cache_dir() -> PathBuf {
    std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"))
        .join("cosmic-screen-recorder")
}

/// Everything a playback run needs. Changing the run number or the edits
/// restarts playback.
#[derive(Debug, Clone)]
pub struct Playback {
    pub run: u64,
    pub path: PathBuf,
    pub from: f64,
    pub info: Info,
    pub project: Project,
    pub background: Arc<Vec<u8>>,
}

impl Hash for Playback {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.run.hash(state);
        self.path.hash(state);
        self.from.to_bits().hash(state);
        (self.info.pre_w, self.info.pre_h).hash(state);
        self.project.render_key().hash(state);
        self.project.end.to_bits().hash(state);
        (Arc::as_ptr(&self.background) as usize).hash(state);
    }
}

#[derive(Debug, Clone)]
pub enum PlayEvent {
    Frame { pixels: Vec<u8>, at: f64 },
    Ended,
}

/// Plays from `from` to the end of the clip at normal speed, yielding
/// finished (rendered) preview frames.
pub fn play(p: &Playback) -> impl Stream<Item = PlayEvent> + use<> {
    let p = p.clone();
    cosmic::iced::stream::channel(2, async move |mut tx| {
        let i = &p.info;
        let length = (p.project.end - p.from).max(0.0);
        // Decode as fast as ffmpeg can and keep time ourselves: letting
        // ffmpeg pace itself (-re) stalls on stretches where the file has no
        // new frames.
        let Ok(mut child) = decoder(&p.path, p.from, Some(length + 0.1), None, FPS, i.dec_w, i.dec_h).spawn()
        else {
            let _ = tx.send(PlayEvent::Ended).await;
            return;
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = tx.send(PlayEvent::Ended).await;
            return;
        };
        // Sound plays through ffmpeg, started together with the pictures;
        // it is stopped when playback stops (the stream is dropped).
        let _sound = i.has_audio.then(|| {
            Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-ss", &format!("{:.3}", p.from)])
                .args(["-t", &format!("{length:.3}"), "-i"])
                .arg(&p.path)
                .args(["-vn", "-f", "pulse", "-buffer_duration", "40", "Screen Recorder preview"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .ok()
        });
        let size = render::Yuv::size(i.dec_w, i.dec_h);
        let mut src = vec![0u8; size];
        let mut yuv = vec![0u8; render::Yuv::size(i.pre_w, i.pre_h)];
        let mut n = 0u64;
        let started = tokio::time::Instant::now();
        let frame_time = std::time::Duration::from_secs_f64(1.0 / FPS);
        loop {
            let at = p.from + n as f64 / FPS;
            if at > p.project.end || stdout.read_exact(&mut src).await.is_err() {
                break;
            }
            let due = started + frame_time * n as u32;
            let now = tokio::time::Instant::now();
            if now > due + frame_time {
                // Running late: skip drawing this frame to catch up.
                n += 1;
                continue;
            }
            tokio::time::sleep_until(due).await;
            render::render(
                &src,
                i.dec_w,
                i.dec_h,
                &p.background,
                &p.project.bg,
                p.project.camera(at),
                i.pre_w,
                i.pre_h,
                &mut yuv,
            );
            let pixels = render::yuv_to_rgba(&yuv, i.pre_w, i.pre_h);
            if tx.send(PlayEvent::Frame { pixels, at }).await.is_err() {
                return;
            }
            n += 1;
        }
        let _ = tx.send(PlayEvent::Ended).await;
        // Keep the stream open so the subscription is not restarted.
        std::future::pending::<()>().await;
    })
}

#[derive(Debug, Clone)]
pub enum ExportEvent {
    Progress(f32),
    Done(Result<PathBuf, String>),
}

/// What to export as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Uhd,
    FullHd,
    Hd,
    Small,
    Gif,
}

impl Format {
    pub const ALL: [Format; 5] = [Format::Uhd, Format::FullHd, Format::Hd, Format::Small, Format::Gif];
    pub const LABELS: [&'static str; 5] = ["4K", "1080p", "720p", "360p", "GIF"];

    /// The short side of the picture, in pixels.
    fn short_side(self) -> u32 {
        match self {
            Format::Uhd => 2160,
            Format::FullHd => 1080,
            Format::Hd => 720,
            Format::Small => 360,
            Format::Gif => 480,
        }
    }

    /// Frames per second, for videos exported at `video_fps`.
    fn fps(self, video_fps: u32) -> f64 {
        match self {
            // GIFs get big quickly; 15 fps still looks smooth for screens.
            Format::Gif => 15.0,
            _ => video_fps as f64,
        }
    }

    /// Output size for a source of `src_w`×`src_h` (same shape, even sides).
    pub fn size(self, src_w: u32, src_h: u32) -> (u32, u32) {
        let short = self.short_side() as f64;
        let (w, h) = if src_w >= src_h {
            (short * src_w as f64 / src_h as f64, short)
        } else {
            (short, short * src_h as f64 / src_w as f64)
        };
        // Round to a multiple of 8, so a 1366×768 laptop screen gives the
        // standard 3840×2160 rather than 3842×2160.
        let snap = |v: f64| (((v / 8.0).round() as u32) * 8).max(8);
        (snap(w), snap(h))
    }

    /// Added to the file name, e.g. " 1080p".
    pub fn suffix(self) -> &'static str {
        match self {
            Format::Uhd => " 4K",
            Format::FullHd => " 1080p",
            Format::Hd => " 720p",
            Format::Small => " 360p",
            Format::Gif => "",
        }
    }
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Format::Gif => "gif",
            _ => "mp4",
        }
    }
}

/// Frame rate and quality for video exports, from the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    pub fps: u32,
    /// x264 CRF: lower is better picture, bigger file.
    pub crf: u8,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions { fps: 30, crf: 20 }
    }
}

/// Exports the clip with all edits to `out`.
pub fn export(
    path: PathBuf,
    project: Project,
    info: Info,
    format: Format,
    out: PathBuf,
    opts: ExportOptions,
) -> impl Stream<Item = ExportEvent> {
    cosmic::iced::stream::channel(4, async move |mut tx| {
        let result = export_inner(&path, &project, &info, format, out, opts, &mut tx).await;
        let _ = tx.send(ExportEvent::Done(result)).await;
    })
}

type Progress = cosmic::iced::futures::channel::mpsc::Sender<ExportEvent>;

async fn run_ffmpeg(cmd: &mut Command) -> Result<(), String> {
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|e| e.to_string())?;
    status.success().then_some(()).ok_or_else(|| "Could not export the clip".to_string())
}

async fn export_inner(
    path: &Path,
    project: &Project,
    info: &Info,
    format: Format,
    out: PathBuf,
    opts: ExportOptions,
    tx: &mut Progress,
) -> Result<PathBuf, String> {
    let gif = format == Format::Gif;
    let length = (project.end - project.start).max(0.1);
    let (w, h) = format.size(info.src_w, info.src_h);

    // Nothing to draw: just cut (and resize) the clip, which is much faster.
    if !gif && project.zooms.is_empty() && project.bg.is_none() {
        let _ = tx.send(ExportEvent::Progress(0.5)).await;
        let result = run_ffmpeg(
            Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-y", "-ss", &format!("{:.3}", project.start), "-i"])
                .arg(path)
                .args(["-t", &format!("{length:.3}")])
                .args(["-vf", &format!("scale={w}:{h}:flags=lanczos,fps={}", opts.fps)])
                .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", &opts.crf.to_string()])
                .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
                .args(["-map", "0:v:0", "-map", "0:a:0?", "-c:a", "aac", "-b:a", "160k"])
                .arg(&out),
        )
        .await;
        return match result {
            Ok(()) => Ok(out),
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                Err(e)
            }
        };
    }

    // GIFs are drawn to a lossless temporary video first, then turned into
    // a GIF with a palette made for this clip (much better colours).
    let tmp = gif.then(|| cache_dir().join(format!("gif-{}.mkv", std::process::id())));
    let video_out = tmp.clone().unwrap_or_else(|| out.clone());
    let draw_share = if gif { 0.8 } else { 1.0 };
    let result = draw_video(path, project, info, format, opts, (w, h), &video_out, draw_share, tx).await;
    let result = match (result, &tmp) {
        (Ok(()), Some(tmp)) => {
            let palette = tmp.with_extension("png");
            let r = async {
                run_ffmpeg(
                    Command::new("ffmpeg")
                        .args(["-v", "error", "-nostdin", "-y", "-i"])
                        .arg(tmp)
                        .args(["-vf", "palettegen=stats_mode=diff"])
                        .arg(&palette),
                )
                .await?;
                let _ = tx.send(ExportEvent::Progress(0.9)).await;
                run_ffmpeg(
                    Command::new("ffmpeg")
                        .args(["-v", "error", "-nostdin", "-y", "-i"])
                        .arg(tmp)
                        .arg("-i")
                        .arg(&palette)
                        .args([
                            "-lavfi",
                            "paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle",
                            "-loop",
                            "0",
                        ])
                        .arg(&out),
                )
                .await
            }
            .await;
            let _ = std::fs::remove_file(&palette);
            r
        }
        (r, _) => r,
    };
    if let Some(tmp) = &tmp {
        let _ = std::fs::remove_file(tmp);
    }
    match result {
        Ok(()) => Ok(out),
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            Err(e)
        }
    }
}

/// Decodes the clip, draws every frame with the edits and encodes it.
#[allow(clippy::too_many_arguments)]
async fn draw_video(
    path: &Path,
    project: &Project,
    info: &Info,
    format: Format,
    opts: ExportOptions,
    (w, h): (u32, u32),
    out: &Path,
    share: f32,
    tx: &mut Progress,
) -> Result<(), String> {
    let fps = format.fps(opts.fps);
    let length = (project.end - project.start).max(0.1);

    // Decode only as much detail as the output can show, even at the
    // strongest zoom: smaller exports are faster and look smoother.
    let max_zoom = project.zooms.iter().map(|z| z.scale as f64).fold(1.0, f64::max);
    let need = (w.max(h) as f64 * max_zoom) / info.src_w.max(info.src_h) as f64;
    let (dw, dh) = if need < 1.0 {
        fit(info.src_w, info.src_h, ((info.src_w as f64 * need).ceil() as u32).max(2))
    } else {
        (info.src_w, info.src_h)
    };

    let wallpaper = match &project.bg.fill {
        crate::project::Fill::Wallpaper(p) => load_image(p.clone(), w, h).await,
        _ => None,
    };
    let background = render::draw_background(&project.bg, w, h, dw, dh, wallpaper.as_deref().map(|v| &v[..]));

    let mut dec = decoder(path, project.start, Some(length), None, fps, dw, dh)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut src_out = dec.stdout.take().ok_or("decoder failed")?;
    let mut enc = Command::new("ffmpeg");
    enc.args(["-v", "error", "-nostdin", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p"])
        .args(["-s", &format!("{w}x{h}"), "-r", &fps.to_string(), "-i", "-"]);
    if format == Format::Gif {
        enc.args(["-c:v", "libx264", "-preset", "ultrafast", "-qp", "0"]);
    } else {
        if info.has_audio {
            // The same stretch of sound, straight from the source.
            enc.args(["-ss", &format!("{:.3}", project.start), "-t", &format!("{length:.3}"), "-i"])
                .arg(path)
                .args(["-map", "0:v", "-map", "1:a:0", "-c:a", "aac", "-b:a", "160k"]);
        }
        enc.args(["-c:v", "libx264", "-preset", "veryfast", "-crf", &opts.crf.to_string()])
            .args(["-movflags", "+faststart"]);
    }
    let mut enc = enc
        .arg(out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let enc_in = enc.stdin.take().ok_or("encoder failed")?;

    // Decoding, drawing and encoding overlap: while one frame is drawn the
    // next is being decoded and the last one encoded.
    let total = (length * fps).ceil().max(1.0);
    let background = Arc::new(background);
    let src_size = render::Yuv::size(dw, dh);
    let out_size = render::Yuv::size(w, h);
    let (raw_tx, mut raw_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(3);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(3);
    // Spent buffers go back to be reused.
    let (free_src_tx, mut free_src_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(6);
    let (free_out_tx, mut free_out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(6);
    let reader = tokio::spawn(async move {
        loop {
            let mut buf = free_src_rx.try_recv().unwrap_or_else(|_| vec![0u8; src_size]);
            if src_out.read_exact(&mut buf).await.is_err() || raw_tx.send(buf).await.is_err() {
                break;
            }
        }
    });
    let writer = tokio::spawn(async move {
        let mut enc_in = enc_in;
        while let Some(f) = done_rx.recv().await {
            if enc_in.write_all(&f).await.is_err() {
                return;
            }
            let _ = free_out_tx.try_send(f);
        }
    });
    let mut n = 0u64;
    while let Some(s) = raw_rx.recv().await {
        let at = project.start + n as f64 / fps;
        let cam = project.camera(at);
        let mut f = free_out_rx.try_recv().unwrap_or_else(|_| vec![0u8; out_size]);
        let (bgd, bgs) = (background.clone(), project.bg.clone());
        let (s, f) = tokio::task::spawn_blocking(move || {
            render::render(&s, dw, dh, &bgd, &bgs, cam, w, h, &mut f);
            (s, f)
        })
        .await
        .map_err(|e| e.to_string())?;
        let _ = free_src_tx.try_send(s);
        if done_tx.send(f).await.is_err() {
            break;
        }
        n += 1;
        if n % 10 == 0 {
            let p = (n as f64 / total).min(1.0) as f32 * share;
            let _ = tx.send(ExportEvent::Progress(p)).await;
        }
    }
    drop(done_tx);
    let _ = writer.await;
    reader.abort();
    let status = enc.wait().await.map_err(|e| e.to_string())?;
    let _ = dec.wait().await;
    if status.success() && n > 0 {
        Ok(())
    } else {
        Err("Could not export the clip".into())
    }
}

/// The user's Videos folder (created if missing).
pub fn videos_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    let dir = std::process::Command::new("xdg-user-dir")
        .arg("VIDEOS")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|d| !d.is_empty() && *d != home)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&home).join("Videos"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// e.g. ~/Videos/Recording 2026-12-05 14-03-22.mp4
pub fn new_output_path(dir: &Path, kind: &str, suffix: &str, ext: &str) -> PathBuf {
    let _ = std::fs::create_dir_all(dir);
    let stamp = local_time_stamp();
    let mut path = dir.join(format!("{kind} {stamp}{suffix}.{ext}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{kind} {stamp}{suffix} ({n}).{ext}"));
        n += 1;
    }
    path
}

fn local_time_stamp() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        format!(
            "{:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}
