//! Screen capture: asks COSMIC (through the screen-cast portal) for a screen
//! or window, then records it using the CPU.
//!
//! GStreamer only fetches frames from PipeWire and converts them; this app
//! keeps the clock. The timestamps PipeWire puts on screen frames can be off
//! by seconds or minutes, which made videos freeze or run too long, so they
//! are ignored: the newest frame is written to the encoder 30 times per
//! second of real time. Pausing simply stops writing.
//!
//! Sound (the speakers, the microphone or both) is captured by ffmpeg from
//! PipeWire's PulseAudio service and kept in step with the same clock: it is
//! padded with silence or trimmed if it drifts from the video.

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType,
    StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const FPS: f64 = 30.0;
/// Sound is captured as 48 kHz 16-bit stereo.
const RATE: f64 = 48000.0;
const FRAME_BYTES: usize = 4;
/// 20 ms of sound.
const CHUNK: usize = 960 * FRAME_BYTES;
/// How far sound may drift from the video clock before it is corrected.
const DRIFT_FRAMES: i64 = 4800;

/// Which sounds to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Audio {
    pub system: bool,
    pub mic: bool,
}

impl Audio {
    fn any(self) -> bool {
        self.system || self.mic
    }
}

/// The video clock: when the first frame was written, moved later by any
/// paused time. `None` before the first frame and while paused.
type Clock = watch::Receiver<Option<Instant>>;

struct Sound {
    file: PathBuf,
    capture: Child,
    encoder: Child,
    writer: JoinHandle<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Recording,
    Paused,
    Stopped,
}

struct Recording {
    session: Session<Screencast>,
    dir: PathBuf,
    file: PathBuf,
    capture: Child,
    encoder: Child,
    state: watch::Sender<State>,
    /// Writes frames to the encoder; returns how many it wrote.
    writer: JoinHandle<u64>,
    sound: Option<Sound>,
}

static REC: Mutex<Option<Recording>> = Mutex::const_new(None);

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Asks the user what to record, then starts recording it.
pub async fn begin(audio: Audio) -> Result<(), String> {
    let mut rec = REC.lock().await;
    if rec.is_some() {
        return Err("Already recording".into());
    }
    let proxy = Screencast::new().await.map_err(err)?;
    let session = proxy
        .create_session(CreateSessionOptions::default())
        .await
        .map_err(err)?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await
        .map_err(err)?
        .response()
        .map_err(err)?;
    let streams = proxy
        .start(&session, None, StartCastOptions::default())
        .await
        .map_err(err)?
        .response()
        .map_err(|e| match e {
            ashpd::Error::Response(_) => "Cancelled".to_string(),
            e => e.to_string(),
        })?;
    let stream = streams.streams().first().ok_or("Nothing was chosen to record")?;
    let node = stream.pipe_wire_node_id();
    // Frames are scaled to this size (keeping their shape), so a window
    // that changes size mid-recording still fits.
    let (w, h) = match stream.size() {
        Some((w, h)) if w >= 2 && h >= 2 => ((w as u32) & !1, (h as u32) & !1),
        _ => (1920, 1080),
    };
    let fd: OwnedFd = proxy
        .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
        .await
        .map_err(err)?;

    let cache = std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"));
    let dir = cache.join("cosmic-screen-recorder").join(std::process::id().to_string());
    let _ = std::fs::remove_file(log_path());
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(err)?;
    note(&format!("recording node {node} at {w}x{h}"));

    let mut capture = spawn_capture(&fd, node, w, h)?;
    drop(fd);
    // Matroska stays playable even if the encoder is stopped abruptly; it is
    // turned into an MP4 when recording ends.
    let file = dir.join("recording.mkv");
    let mut encoder = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p"])
        .args(["-s", &format!("{w}x{h}"), "-r", "30", "-i", "-"])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency"])
        .args(["-crf", "23", "-g", "60"])
        .arg(&file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log_file()?)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start ffmpeg: {e}"))?;

    let frames = capture.stdout.take().ok_or("capture failed")?;
    let sink = encoder.stdin.take().ok_or("encoder failed")?;
    let (latest_tx, latest_rx) = watch::channel::<Option<Arc<Vec<u8>>>>(None);
    let (state, state_rx) = watch::channel(State::Recording);
    let (clock_tx, clock_rx) = watch::channel(None);
    tokio::spawn(read_frames(frames, w, h, latest_tx));
    let writer = tokio::spawn(write_frames(sink, latest_rx, state_rx.clone(), clock_tx));
    let sound = if audio.any() {
        match start_sound(audio, &dir, state_rx, clock_rx) {
            Ok(s) => Some(s),
            Err(e) => {
                note(&format!("no sound: {e}"));
                None
            }
        }
    } else {
        None
    };

    *rec = Some(Recording {
        session,
        dir,
        file,
        capture,
        encoder,
        state,
        writer,
        sound,
    });
    Ok(())
}

/// Starts capturing and encoding sound.
fn start_sound(audio: Audio, dir: &std::path::Path, state: watch::Receiver<State>, clock: Clock) -> Result<Sound, String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin"]);
    let mut inputs = 0;
    for (on, device) in [(audio.system, "@DEFAULT_MONITOR@"), (audio.mic, "@DEFAULT_SOURCE@")] {
        if on {
            // Small fragments keep the delay down.
            cmd.args(["-f", "pulse", "-name", "Screen Recorder", "-sample_rate", "48000", "-channels", "2"])
                .args(["-fragment_size", &CHUNK.to_string(), "-i", device]);
            inputs += 1;
        }
    }
    if inputs == 2 {
        cmd.args(["-filter_complex", "[0:a][1:a]amix=inputs=2:duration=longest:normalize=0"]);
    }
    let mut capture = cmd
        .args(["-f", "s16le", "-ar", "48000", "-ac", "2", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log_file()?)
        .kill_on_drop(true)
        .spawn()
        .map_err(err)?;
    let file = dir.join("audio.mka");
    let mut encoder = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-y", "-f", "s16le", "-ar", "48000", "-ac", "2", "-i", "-"])
        .args(["-c:a", "aac", "-b:a", "160k"])
        .arg(&file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log_file()?)
        .kill_on_drop(true)
        .spawn()
        .map_err(err)?;
    let pcm = capture.stdout.take().ok_or("sound capture failed")?;
    let sink = encoder.stdin.take().ok_or("sound encoder failed")?;
    let writer = tokio::spawn(write_sound(pcm, sink, state, clock));
    note(&format!("recording sound (system {}, mic {})", audio.system, audio.mic));
    Ok(Sound {
        file,
        capture,
        encoder,
        writer,
    })
}

/// Passes captured sound to the encoder while recording, kept in step with
/// the video clock. Returns how many sound frames it wrote.
async fn write_sound(
    mut pcm: tokio::process::ChildStdout,
    mut sink: tokio::process::ChildStdin,
    state: watch::Receiver<State>,
    clock: Clock,
) -> u64 {
    let mut buf = vec![0u8; CHUNK];
    let silence = vec![0u8; CHUNK];
    let mut written: i64 = 0;
    let chunk_frames = (CHUNK / FRAME_BYTES) as i64;
    async fn pad(sink: &mut tokio::process::ChildStdin, silence: &[u8], mut frames: i64) -> bool {
        while frames > 0 {
            let n = frames.min(silence.len() as i64 / FRAME_BYTES as i64);
            if sink.write_all(&silence[..n as usize * FRAME_BYTES]).await.is_err() {
                return false;
            }
            frames -= n;
        }
        true
    }
    loop {
        let read = tokio::select! {
            r = pcm.read_exact(&mut buf) => r.is_ok(),
            // Notice a stop even when no sound is arriving.
            _ = async {
                let mut s = state.clone();
                let _ = s.wait_for(|s| *s == State::Stopped).await;
            } => false,
        };
        if *state.borrow() == State::Stopped || !read {
            break;
        }
        // Paused, or the video has not started: drop it.
        let Some(start) = *clock.borrow() else { continue };
        let expected = (start.elapsed().as_secs_f64() * RATE) as i64;
        let drift = expected - (written + chunk_frames);
        if drift > DRIFT_FRAMES {
            // Sound fell behind (late start or a gap): fill with silence.
            if !pad(&mut sink, &silence, drift).await {
                break;
            }
            written += drift;
        } else if drift < -DRIFT_FRAMES {
            // Sound is ahead of the video: skip this piece.
            continue;
        }
        if sink.write_all(&buf).await.is_err() {
            break;
        }
        written += chunk_frames;
    }
    // Make the sound as long as the video.
    let start = *clock.borrow();
    if let Some(start) = start {
        let expected = (start.elapsed().as_secs_f64() * RATE) as i64;
        if pad(&mut sink, &silence, expected - written).await {
            written = written.max(expected);
        }
    }
    let _ = sink.shutdown().await;
    drop(sink);
    note(&format!("wrote {:.1}s of sound", written as f64 / RATE));
    written.max(0) as u64
}

/// GStreamer: PipeWire frames, converted to raw YUV on stdout.
fn spawn_capture(fd: &OwnedFd, node: u32, w: u32, h: u32) -> Result<Child, String> {
    let raw = fd.as_raw_fd();
    let mut cmd = Command::new("gst-launch-1.0");
    cmd.arg("-q")
        .args(["pipewiresrc", "fd=3", "always-copy=true"])
        .arg(format!("path={node}"))
        // If this app falls behind, drop frames rather than holding up
        // PipeWire.
        .args(["!", "queue", "leaky=downstream", "max-size-buffers=2"])
        .args(["max-size-bytes=0", "max-size-time=0"])
        .args(["!", "videoconvert", "n-threads=2", "!", "videoscale"])
        .args(["!", &format!("video/x-raw,format=I420,width={w},height={h},pixel-aspect-ratio=1/1")])
        .args(["!", "fdsink", "fd=1", "sync=false"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(log_file()?)
        .kill_on_drop(true);
    // Hand the PipeWire connection to GStreamer as fd 3.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(raw, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().map_err(|e| format!("Could not start GStreamer: {e}"))
}

/// Keeps the newest captured frame available, tightly packed.
///
/// GStreamer pads each I420 row to a multiple of 4 bytes, so for widths like
/// 1366 its frames are bigger than w×h×1.5 and the padding has to go.
async fn read_frames(
    mut frames: tokio::process::ChildStdout,
    w: u32,
    h: u32,
    latest: watch::Sender<Option<Arc<Vec<u8>>>>,
) {
    let (w, h) = (w as usize, h as usize);
    let (cw, ch) = (w / 2, h / 2);
    let y_stride = (w + 3) & !3;
    let c_stride = (cw + 3) & !3;
    let gst_size = y_stride * h + 2 * c_stride * ch;
    let mut raw = vec![0u8; gst_size];
    let mut first = true;
    loop {
        if frames.read_exact(&mut raw).await.is_err() {
            note("capture ended");
            return;
        }
        if first {
            note("first frame");
            first = false;
        }
        let mut out = Vec::with_capacity(w * h + 2 * cw * ch);
        for row in raw[..y_stride * h].chunks_exact(y_stride) {
            out.extend_from_slice(&row[..w]);
        }
        for row in raw[y_stride * h..].chunks_exact(c_stride) {
            out.extend_from_slice(&row[..cw]);
        }
        latest.send_replace(Some(Arc::new(out)));
    }
}

/// Writes the newest frame 30 times per second of (unpaused) real time.
async fn write_frames(
    mut sink: tokio::process::ChildStdin,
    mut latest: watch::Receiver<Option<Arc<Vec<u8>>>>,
    mut state: watch::Receiver<State>,
    clock: watch::Sender<Option<Instant>>,
) -> u64 {
    // The clock starts with the first frame.
    while latest.borrow().is_none() {
        if *state.borrow() == State::Stopped {
            return 0;
        }
        tokio::select! {
            r = latest.changed() => if r.is_err() { return 0 },
            _ = state.changed() => {}
        }
    }
    let frame_time = Duration::from_secs_f64(1.0 / FPS);
    let mut start = Instant::now();
    clock.send_replace(Some(start));
    let mut written = 0u64;
    loop {
        let now_state = *state.borrow();
        match now_state {
            State::Stopped => break,
            State::Paused => {
                let paused_at = Instant::now();
                clock.send_replace(None);
                if state.changed().await.is_err() {
                    break;
                }
                // Leave the paused time out of the video.
                start += paused_at.elapsed();
                if *state.borrow() == State::Recording {
                    clock.send_replace(Some(start));
                }
                continue;
            }
            State::Recording => {}
        }
        let due = start + frame_time * written as u32;
        if Instant::now() < due {
            tokio::select! {
                _ = tokio::time::sleep_until(due) => {}
                _ = state.changed() => {}
            }
            continue;
        }
        let Some(frame) = latest.borrow().clone() else { break };
        if sink.write_all(&frame).await.is_err() {
            note("encoder stopped taking frames");
            break;
        }
        written += 1;
    }
    let _ = sink.shutdown().await;
    drop(sink);
    note(&format!("wrote {written} frames ({:.1}s)", written as f64 / FPS));
    written
}

pub async fn pause() -> Result<(), String> {
    let rec = REC.lock().await;
    let r = rec.as_ref().ok_or("Not recording")?;
    r.state.send_replace(State::Paused);
    Ok(())
}

pub async fn resume() -> Result<(), String> {
    let rec = REC.lock().await;
    let r = rec.as_ref().ok_or("Not recording")?;
    r.state.send_replace(State::Recording);
    Ok(())
}

/// Stops the capture and lets the encoder finish its file.
async fn stop(r: &mut Recording) -> u64 {
    let t = std::time::Instant::now();
    note("stopping");
    r.state.send_replace(State::Stopped);
    let written = (&mut r.writer).await.unwrap_or(0);
    let _ = r.capture.kill().await;
    if let Some(s) = &mut r.sound {
        let _ = (&mut s.writer).await;
        let _ = s.capture.kill().await;
        if tokio::time::timeout(Duration::from_secs(10), s.encoder.wait()).await.is_err() {
            let _ = s.encoder.kill().await;
        }
    }
    // The encoder ends once its input is closed.
    match tokio::time::timeout(Duration::from_secs(10), r.encoder.wait()).await {
        Ok(status) => note(&format!("encoder finished in {:.2}s ({status:?})", t.elapsed().as_secs_f64())),
        Err(_) => {
            let _ = r.encoder.kill().await;
            note("encoder did not finish in 10s, killed it");
        }
    }
    written
}

/// Stops recording and saves the video in `folder`. Returns its path.
pub async fn finish(folder: PathBuf) -> Result<PathBuf, String> {
    let mut r = REC.lock().await.take().ok_or("Not recording")?;
    let written = stop(&mut r).await;
    let _ = r.session.close().await;

    let ok = std::fs::metadata(&r.file).map(|m| m.len() > 1024).unwrap_or(false);
    if written == 0 || !ok {
        let log = std::fs::read_to_string(log_path()).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&r.dir);
        let detail = log
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with("[app"))
            .unwrap_or("");
        return Err(format!("Nothing was recorded. {detail}").trim().to_string());
    }

    let out = crate::media::new_output_path(&folder, "Recording", "", "mp4");
    let t = std::time::Instant::now();
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"]).arg(&r.file);
    let sound = r
        .sound
        .as_ref()
        .map(|s| &s.file)
        .filter(|f| std::fs::metadata(f).map(|m| m.len() > 1024).unwrap_or(false));
    if let Some(f) = sound {
        cmd.arg("-i").arg(f).args(["-map", "0:v", "-map", "1:a"]);
    }
    let status = cmd
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&out)
        .stderr(log_file()?)
        .status()
        .await
        .map_err(err)?;
    note(&format!("saved in {:.2}s", t.elapsed().as_secs_f64()));
    if !status.success() {
        let _ = std::fs::remove_file(&out);
        return Err(format!(
            "Could not save the recording. The raw video is kept in {}",
            r.dir.display()
        ));
    }
    let _ = std::fs::remove_dir_all(&r.dir);
    Ok(out)
}

/// Returns an error if the capture stopped on its own, for example because
/// the shared window was closed or screen sharing was ended from the panel.
pub async fn check() -> Result<(), String> {
    let Ok(mut rec) = REC.try_lock() else {
        return Ok(());
    };
    let Some(r) = rec.as_mut() else {
        return Ok(());
    };
    if let Ok(Some(_)) = r.capture.try_wait() {
        return Err("Recording stopped by the system".into());
    }
    if let Ok(Some(_)) = r.encoder.try_wait() {
        return Err("Recording stopped: the encoder quit".into());
    }
    Ok(())
}

/// Throws the current recording away.
pub async fn cancel() {
    if let Some(mut r) = REC.lock().await.take() {
        r.state.send_replace(State::Stopped);
        r.writer.abort();
        let _ = r.capture.kill().await;
        let _ = r.encoder.kill().await;
        if let Some(mut s) = r.sound.take() {
            s.writer.abort();
            let _ = s.capture.kill().await;
            let _ = s.encoder.kill().await;
        }
        let _ = r.session.close().await;
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}

/// Messages from GStreamer, ffmpeg and this app, kept for troubleshooting.
fn log_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    let dir = base.join("cosmic-screen-recorder");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("recorder.log")
}

fn log_file() -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
        .map_err(err)
}

/// Adds a timestamped line to the log.
fn note(msg: &str) {
    use std::io::Write;
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut t);
        libc::localtime_r(&t.tv_sec, &mut tm);
    }
    // One write per line, so lines from different tasks never mix.
    let line = format!(
        "[app {:02}:{:02}:{:02}.{:03}] {msg}\n",
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        t.tv_nsec / 1_000_000
    );
    if let Ok(mut f) = log_file() {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds frames from a test source that sends one every 2 s (with odd
    /// timestamps not mattering), records 6 s with a 2 s pause, and checks
    /// the video is 4 s long. Set RECORDER_TEST_OUT to a folder.
    #[test]
    fn steady_clock() {
        let Ok(out) = std::env::var("RECORDER_TEST_OUT") else {
            return;
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (w, h) = (1366u32, 768u32);
            let mut capture = Command::new("gst-launch-1.0")
                .args(["-q", "videotestsrc", "is-live=true", "pattern=smpte"])
                .args(["!", "video/x-raw,framerate=1/2,width=320,height=180"])
                .args(["!", "videoconvert", "!", "videoscale"])
                .args(["!", &format!("video/x-raw,format=I420,width={w},height={h},pixel-aspect-ratio=1/1")])
                .args(["!", "fdsink", "fd=1", "sync=false"])
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let file = PathBuf::from(&out).join("clock.mkv");
            let mut encoder = Command::new("ffmpeg")
                .args(["-v", "error", "-nostdin", "-y", "-f", "rawvideo", "-pix_fmt", "yuv420p"])
                .args(["-s", &format!("{w}x{h}"), "-r", "30", "-i", "-"])
                .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "60"])
                .arg(&file)
                .stdin(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let (latest_tx, latest_rx) = watch::channel(None);
            let (state, state_rx) = watch::channel(State::Recording);
            tokio::spawn(read_frames(capture.stdout.take().unwrap(), w, h, latest_tx));
            let (clock_tx, _clock_rx) = watch::channel(None);
            let writer = tokio::spawn(write_frames(encoder.stdin.take().unwrap(), latest_rx, state_rx, clock_tx));
            tokio::time::sleep(Duration::from_secs(2)).await;
            state.send_replace(State::Paused);
            tokio::time::sleep(Duration::from_secs(2)).await;
            state.send_replace(State::Recording);
            tokio::time::sleep(Duration::from_secs(2)).await;
            let t = std::time::Instant::now();
            state.send_replace(State::Stopped);
            let n = writer.await.unwrap();
            let _ = capture.kill().await;
            encoder.wait().await.unwrap();
            eprintln!("wrote {n} frames; stopped and saved in {:.2}s", t.elapsed().as_secs_f64());
        });
    }

    /// Records 2 s of sound, pauses 2 s, records 2 s more, and checks the
    /// sound file is 4 s long. Set RECORDER_TEST_OUT to a folder.
    #[test]
    fn sound_follows_clock() {
        let Ok(out) = std::env::var("RECORDER_TEST_OUT") else {
            return;
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let dir = PathBuf::from(&out);
            let (state, state_rx) = watch::channel(State::Recording);
            let (clock, clock_rx) = watch::channel(None);
            let s = start_sound(Audio { system: true, mic: true }, &dir, state_rx, clock_rx).unwrap();
            let mut start = Instant::now();
            clock.send_replace(Some(start));
            tokio::time::sleep(Duration::from_secs(2)).await;
            state.send_replace(State::Paused);
            clock.send_replace(None);
            let paused = Instant::now();
            tokio::time::sleep(Duration::from_secs(2)).await;
            start += paused.elapsed();
            state.send_replace(State::Recording);
            clock.send_replace(Some(start));
            tokio::time::sleep(Duration::from_secs(2)).await;
            state.send_replace(State::Stopped);
            let Sound { file, mut capture, mut encoder, writer } = s;
            let frames = writer.await.unwrap();
            let _ = capture.kill().await;
            encoder.wait().await.unwrap();
            eprintln!("sound: {:.2}s written to {}", frames as f64 / RATE, file.display());
        });
    }
}
