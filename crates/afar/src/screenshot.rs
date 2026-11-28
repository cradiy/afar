use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use afar_core::wayland::{CapturedScreenshot, WaylandServer};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct SavedScreenshot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

/// Copies the captured PNG to the Wayland clipboard and atomically writes it into
/// the user's screenshots directory. Clipboard update runs before disk I/O so
/// a read-only or unavailable pictures folder still preserves clipboard copy.
pub(crate) fn complete_capture(
    server: &mut WaylandServer,
    captured: CapturedScreenshot,
) -> io::Result<SavedScreenshot> {
    let png: Arc<[u8]> = Arc::from(captured.png);
    server.set_clipboard_png(Arc::clone(&png));
    let dir = screenshot_directory()?;
    let path = save_png(&dir, &png)?;
    Ok(SavedScreenshot {
        path,
        width: captured.width,
        height: captured.height,
        bytes: png.len(),
    })
}

pub(crate) fn handle_capture_result(
    server: &mut WaylandServer,
    result: io::Result<CapturedScreenshot>,
) {
    match result {
        Ok(captured) => match complete_capture(server, captured) {
            Ok(saved) => log::info!(
                "Saved screenshot to {} ({}x{}, {} bytes)",
                saved.path.display(),
                saved.width,
                saved.height,
                saved.bytes
            ),
            Err(error) => log::error!("Failed to save screenshot: {error}"),
        },
        Err(error) => log::error!("Failed to capture screenshot: {error}"),
    }
}

pub(crate) fn screenshot_directory() -> io::Result<PathBuf> {
    let env_pictures = std::env::var_os("XDG_PICTURES_DIR");
    let config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_pictures_dir(env_pictures.as_deref(), config_home.as_deref(), home.as_deref())
        .map(|pictures| pictures.join("Screenshots"))
}

fn resolve_pictures_dir(
    env_pictures: Option<&OsStr>,
    config_home: Option<&Path>,
    home: Option<&Path>,
) -> io::Result<PathBuf> {
    if let Some(value) = env_pictures.filter(|v| !v.is_empty()) {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return Ok(path);
        }
    }

    let user_dirs_path = config_home
        .filter(|path| path.is_absolute() && !path.as_os_str().is_empty())
        .map(|path| path.join("user-dirs.dirs"))
        .or_else(|| {
            home.filter(|path| path.is_absolute() && !path.as_os_str().is_empty())
                .map(|path| path.join(".config/user-dirs.dirs"))
        });

    if let Some(file_path) = user_dirs_path
        && let Ok(contents) = fs::read_to_string(&file_path)
        && let Some(parsed) = parse_xdg_pictures_dir(&contents, home)
    {
        return Ok(parsed);
    }

    home.filter(|path| path.is_absolute() && !path.as_os_str().is_empty())
        .map(|path| path.join("Pictures"))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "HOME or XDG_PICTURES_DIR is required to locate screenshots directory",
            )
        })
}

fn parse_xdg_pictures_dir(contents: &str, home: Option<&Path>) -> Option<PathBuf> {
    let mut resolved = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rhs) = line.strip_prefix("XDG_PICTURES_DIR=") else {
            continue;
        };
        let value = unquote_xdg_value(rhs.trim())?;
        let candidate = if value == "$HOME" {
            home?.to_path_buf()
        } else if let Some(rest) = value.strip_prefix("$HOME/") {
            home?.join(rest)
        } else {
            PathBuf::from(value)
        };
        if candidate.is_absolute() && !candidate.as_os_str().is_empty() {
            resolved = Some(candidate);
        }
    }
    resolved
}

fn unquote_xdg_value(raw: &str) -> Option<String> {
    let inner = match (raw.strip_prefix('"'), raw.ends_with('"')) {
        (Some(rest), true) if raw.len() >= 2 => &rest[..rest.len() - 1],
        (Some(_), false) => return None,
        _ => raw,
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(ch);
        }
    }
    (!out.is_empty()).then_some(out)
}

struct TemporaryFile(Option<PathBuf>);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(crate) fn save_png(dir: &Path, png: &[u8]) -> io::Result<PathBuf> {
    save_png_with_stamp(dir, png, &timestamp_string())
}

fn save_png_with_stamp(dir: &Path, png: &[u8], stamp: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp_path = dir.join(format!(".screenshot-{}-{seq}.tmp", std::process::id()));
    let mut temp_guard = TemporaryFile(None);
    let mut temp = File::options()
        .write(true)
        .create_new(true)
        .open(&temp_path)?;
    temp_guard.0 = Some(temp_path.clone());
    temp.write_all(png)?;
    temp.flush()?;
    drop(temp);

    for suffix in 0u32..1000 {
        let filename = if suffix == 0 {
            format!("Screenshot-{stamp}.png")
        } else {
            format!("Screenshot-{stamp}-{suffix}.png")
        };
        let path = dir.join(filename);
        match fs::hard_link(&temp_path, &path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) if error.kind() == io::ErrorKind::Unsupported => {
                match File::options().write(true).create_new(true).open(&path) {
                    Ok(mut direct) => {
                        direct.write_all(png)?;
                        direct.flush()?;
                        return Ok(path);
                    }
                    Err(open_err) if open_err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(open_err) => return Err(open_err),
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Exhausted screenshot filename collision retries",
    ))
}

fn timestamp_string() -> String {
    if let Ok(output) = Command::new("date").arg("+%Y-%m-%d_%H-%M-%S").output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let trimmed = text.trim();
        if trimmed.len() >= 19
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return trimmed.to_owned();
        }
    }
    format_utc_timestamp(SystemTime::now())
}

fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_directory_follows_xdg_env_user_dirs_and_home_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let config = home.join(".config");
        fs::create_dir_all(&config).unwrap();
        fs::write(
            config.join("user-dirs.dirs"),
            "# Comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/My\\\"Shots\\\"\"\n",
        )
        .unwrap();

        assert_eq!(
            resolve_pictures_dir(
                Some(OsStr::new("/tmp/custom-pics")),
                Some(&config),
                Some(&home)
            )
            .unwrap(),
            PathBuf::from("/tmp/custom-pics")
        );

        assert_eq!(
            resolve_pictures_dir(None, Some(&config), Some(&home)).unwrap(),
            home.join("My\"Shots\"")
        );

        fs::write(
            config.join("user-dirs.dirs"),
            "XDG_PICTURES_DIR=\"relative/ignored\"\n",
        )
        .unwrap();
        assert_eq!(
            resolve_pictures_dir(None, Some(&config), Some(&home)).unwrap(),
            home.join("Pictures")
        );
    }

    #[test]
    fn save_png_creates_missing_directory_and_avoids_overwriting_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let shots = dir.path().join("Pictures/Screenshots");
        let first = save_png_with_stamp(&shots, b"png-1", "2026-11-29_02-00-00").unwrap();
        let second = save_png_with_stamp(&shots, b"png-2", "2026-11-29_02-00-00").unwrap();
        let third = save_png_with_stamp(&shots, b"png-3", "2026-11-29_02-00-00").unwrap();

        assert_eq!(first.file_name().unwrap(), "Screenshot-2026-11-29_02-00-00.png");
        assert_eq!(
            second.file_name().unwrap(),
            "Screenshot-2026-11-29_02-00-00-1.png"
        );
        assert_eq!(
            third.file_name().unwrap(),
            "Screenshot-2026-11-29_02-00-00-2.png"
        );
        assert_eq!(fs::read(&first).unwrap(), b"png-1");
        assert_eq!(fs::read(&second).unwrap(), b"png-2");
        assert_eq!(fs::read(&third).unwrap(), b"png-3");
    }
}
