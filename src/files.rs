//! Where files go: the folder picker and Save dialog (COSMIC's own, through
//! the file-chooser portal), renaming and moving recordings, and the saved
//! settings.

use std::path::{Path, PathBuf};

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};

use crate::recorder::Audio;

/// Settings kept between runs.
#[derive(Debug, Clone)]
pub struct Settings {
    pub audio: Audio,
    /// Where new recordings are saved.
    pub folder: PathBuf,
}

/// ~/.config/cosmic-screen-recorder
fn config_dir() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"))
        .join("cosmic-screen-recorder")
}

impl Settings {
    pub fn load() -> Settings {
        let dir = config_dir();
        // Version 0.1.0 kept only the sound settings, in "audio".
        let text = std::fs::read_to_string(dir.join("settings"))
            .or_else(|_| std::fs::read_to_string(dir.join("audio")))
            .unwrap_or_default();
        let value = |key: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_string)
        };
        let flag = |key: &str, default: bool| value(key).map(|v| v.trim() == "1").unwrap_or(default);
        let folder = value("folder")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(crate::media::videos_dir);
        Settings {
            audio: Audio {
                system: flag("system", true),
                mic: flag("mic", false),
            },
            folder,
        }
    }

    pub fn save(&self) {
        let dir = config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let text = format!(
            "system={}\nmic={}\nfolder={}\n",
            self.audio.system as u8,
            self.audio.mic as u8,
            self.folder.display()
        );
        let _ = std::fs::write(dir.join("settings"), text);
    }
}

/// Turns a file:// URI from the portal into a path.
fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

fn first_path(files: SelectedFiles) -> Option<PathBuf> {
    files.uris().first().and_then(|u| uri_to_path(u.as_str()))
}

/// Asks for a folder. `None` if cancelled.
pub async fn pick_folder(title: String, start: PathBuf) -> Option<PathBuf> {
    let request = SelectedFiles::open_file()
        .title(title.as_str())
        .accept_label("Choose folder")
        .modal(true)
        .directory(true)
        .current_folder(&start)
        .ok()?;
    let files = request.send().await.ok()?.response().ok()?;
    first_path(files).filter(|p| p.is_dir())
}

/// Asks where to save a file, starting with `name` in `folder`. The answer
/// always gets the extension `ext`. `None` if cancelled.
pub async fn pick_save(title: String, name: String, folder: PathBuf, ext: &'static str) -> Option<PathBuf> {
    let filter = match ext {
        "gif" => FileFilter::new("GIF image").mimetype("image/gif").glob("*.gif"),
        _ => FileFilter::new("MP4 video").mimetype("video/mp4").glob("*.mp4"),
    };
    let request = SelectedFiles::save_file()
        .title(title.as_str())
        .accept_label("Save")
        .modal(true)
        .current_name(name.as_str())
        .filter(filter)
        .current_folder(&folder)
        .ok()?;
    let files = request.send().await.ok()?.response().ok()?;
    let mut path = first_path(files)?;
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        let mut name = path.file_name()?.to_os_string();
        name.push(".");
        name.push(ext);
        path.set_file_name(name);
    }
    Some(path)
}

/// Checks a new file name (without extension) typed by the user.
pub fn valid_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The name cannot be empty".into());
    }
    if name.contains('/') || name == "." || name == ".." {
        return Err("The name cannot contain \u{201c}/\u{201d}".into());
    }
    Ok(name)
}

/// Moves (or renames) a file, also across drives. Refuses to replace an
/// existing file.
pub async fn move_file(from: PathBuf, to: PathBuf) -> Result<PathBuf, String> {
    if to == from {
        return Ok(to);
    }
    if tokio::fs::try_exists(&to).await.unwrap_or(false) {
        return Err(format!("\u{201c}{}\u{201d} already exists there", file_name(&to)));
    }
    match tokio::fs::rename(&from, &to).await {
        Ok(()) => Ok(to),
        // Another drive: copy, then remove the original.
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            if let Err(e) = tokio::fs::copy(&from, &to).await {
                let _ = tokio::fs::remove_file(&to).await;
                return Err(format!("Could not move the file: {e}"));
            }
            let _ = tokio::fs::remove_file(&from).await;
            Ok(to)
        }
        Err(e) => Err(format!("Could not move the file: {e}")),
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The file name without its extension.
pub fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A folder as people say it: "Videos", or "~/Projects/demos".
pub fn folder_label(dir: &Path) -> String {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let (prefix, rest) = match dir.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => return "Home".into(),
        Ok(rest) if rest.components().count() == 1 => return rest.display().to_string(),
        Ok(rest) => ("~/", rest),
        Err(_) => ("/", dir.strip_prefix("/").unwrap_or(dir)),
    };
    // Long paths keep only their last two folders.
    let parts: Vec<_> = rest.iter().map(|c| c.to_string_lossy()).collect();
    if parts.len() > 3 {
        format!("\u{2026}/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        format!("{prefix}{}", parts.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        assert_eq!(
            uri_to_path("file:///home/me/My%20Videos/a%25b.mp4"),
            Some(PathBuf::from("/home/me/My Videos/a%b.mp4"))
        );
        assert_eq!(uri_to_path("file:///x/caf%C3%A9"), Some(PathBuf::from("/x/café")));
        assert_eq!(uri_to_path("https://x"), None);
    }

    #[test]
    fn rename_and_move() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = std::env::temp_dir().join(format!("csr-test-{}", std::process::id()));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let a = dir.join("Recording.mp4");
        std::fs::write(&a, b"video").unwrap();
        std::fs::write(sub.join("Taken.mp4"), b"other").unwrap();
        rt.block_on(async {
            let b = move_file(a.clone(), dir.join("My demo.mp4")).await.unwrap();
            assert!(b.exists() && !a.exists());
            let c = move_file(b.clone(), sub.join("My demo.mp4")).await.unwrap();
            assert_eq!(std::fs::read(&c).unwrap(), b"video");
            // Never replaces a file that is already there.
            assert!(move_file(c.clone(), sub.join("Taken.mp4")).await.is_err());
            assert_eq!(std::fs::read(sub.join("Taken.mp4")).unwrap(), b"other");
        });
        assert!(valid_name("  ").is_err());
        assert!(valid_name("a/b").is_err());
        assert_eq!(valid_name(" Demo ").unwrap(), "Demo");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
