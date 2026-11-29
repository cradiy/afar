use std::{
    collections::{HashMap, VecDeque},
    ffi::OsStr,
    fmt::Write as _,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use afar_core::wayland::{CapturedScreenshot, WaylandServer};
use futures_lite::{StreamExt, future};
use zbus::{Connection, zvariant::Value};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static NOTIFIER: OnceLock<async_channel::Sender<NotificationPayload>> = OnceLock::new();

const NOTIFICATION_QUEUE_CAPACITY: usize = 16;
const MAX_TRACKED_NOTIFICATIONS: usize = 32;

pub(crate) struct SavedScreenshot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

pub(crate) enum CaptureOutcome {
    Saved(SavedScreenshot),
    CopiedOnly {
        width: u32,
        height: u32,
        error: io::Error,
    },
}

/// Copies the captured PNG to the Wayland clipboard and atomically writes it into
/// the user's screenshots directory. Clipboard update runs before disk I/O so
/// a read-only or unavailable pictures folder still preserves clipboard copy.
pub(crate) fn complete_capture_outcome(
    server: &mut WaylandServer,
    captured: CapturedScreenshot,
    dir: io::Result<PathBuf>,
) -> CaptureOutcome {
    let png: Arc<[u8]> = Arc::from(captured.png);
    server.set_clipboard_png(Arc::clone(&png));
    match dir.and_then(|dir| save_png(&dir, &png)) {
        Ok(path) => CaptureOutcome::Saved(SavedScreenshot {
            path,
            width: captured.width,
            height: captured.height,
            bytes: png.len(),
        }),
        Err(error) => CaptureOutcome::CopiedOnly {
            width: captured.width,
            height: captured.height,
            error,
        },
    }
}

pub(crate) fn handle_capture_result(
    server: &mut WaylandServer,
    result: io::Result<CapturedScreenshot>,
) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match result {
        Ok(captured) => match complete_capture_outcome(server, captured, screenshot_directory()) {
            CaptureOutcome::Saved(saved) => {
                log::info!(
                    "Saved screenshot to {} ({}x{}, {} bytes)",
                    saved.path.display(),
                    saved.width,
                    saved.height,
                    saved.bytes
                );
                dispatch_notification(NotificationPayload::saved(&saved, home.as_deref()));
            }
            CaptureOutcome::CopiedOnly {
                width,
                height,
                error,
            } => {
                log::error!("Failed to save screenshot: {error}");
                dispatch_notification(NotificationPayload::copied_only(width, height, &error));
            }
        },
        Err(error) => {
            log::error!("Failed to capture screenshot: {error}");
            dispatch_notification(NotificationPayload::failed(&error));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NotificationPayload {
    summary: String,
    body: String,
    icon: &'static str,
    image_path: Option<PathBuf>,
    actions: Vec<(&'static str, &'static str)>,
    urgency: u8,
}

impl NotificationPayload {
    fn saved(saved: &SavedScreenshot, home: Option<&Path>) -> Self {
        let display_path = abbreviate_home(&saved.path, home);
        Self {
            summary: "Screenshot saved".to_owned(),
            body: format!(
                "{} ({}\u{00d7}{})\nCopied to clipboard",
                escape_markup(&display_path),
                saved.width,
                saved.height
            ),
            icon: "camera-photo-symbolic",
            image_path: Some(saved.path.clone()),
            actions: vec![("default", "Open"), ("open-folder", "Show in folder")],
            urgency: 1,
        }
    }

    fn copied_only(width: u32, height: u32, error: &io::Error) -> Self {
        Self {
            summary: "Screenshot copied".to_owned(),
            body: format!(
                "Copied to clipboard ({width}\u{00d7}{height}), but failed to save: {}",
                escape_markup(&error.to_string())
            ),
            icon: "camera-photo-symbolic",
            image_path: None,
            actions: Vec::new(),
            urgency: 1,
        }
    }

    fn failed(error: &io::Error) -> Self {
        Self {
            summary: "Screenshot failed".to_owned(),
            body: escape_markup(&error.to_string()),
            icon: "dialog-error-symbolic",
            image_path: None,
            actions: Vec::new(),
            urgency: 2,
        }
    }
}

fn abbreviate_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home.filter(|home| home.is_absolute() && !home.as_os_str().is_empty())
        && let Ok(relative) = path.strip_prefix(home)
    {
        return if relative.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~/{}", relative.to_string_lossy())
        };
    }
    path.to_string_lossy().into_owned()
}

fn escape_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn path_to_file_uri(path: &Path) -> String {
    let bytes = path.as_os_str().as_encoded_bytes();
    let mut uri = String::with_capacity("file://".len() + bytes.len());
    uri.push_str("file://");
    for &byte in bytes {
        if matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/'
        ) {
            uri.push(byte as char);
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
}

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications",
    gen_blocking = false
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.FileManager1",
    default_service = "org.freedesktop.FileManager1",
    default_path = "/org/freedesktop/FileManager1",
    gen_blocking = false
)]
trait FileManager1 {
    fn show_items(&self, uris: &[&str], startup_id: &str) -> zbus::Result<()>;
}

struct ActiveNotifier<'a> {
    connection: Connection,
    proxy: NotificationsProxy<'a>,
    actions: ActionInvokedStream,
    closed: NotificationClosedStream,
}

async fn connect_notifier() -> zbus::Result<ActiveNotifier<'static>> {
    let connection = Connection::session().await?;
    let proxy = NotificationsProxy::new(&connection).await?;
    let actions = proxy.receive_action_invoked().await?;
    let closed = proxy.receive_notification_closed().await?;
    Ok(ActiveNotifier {
        connection,
        proxy,
        actions,
        closed,
    })
}

async fn send_notification(
    proxy: &NotificationsProxy<'_>,
    payload: &NotificationPayload,
) -> zbus::Result<u32> {
    let mut flat_actions = Vec::with_capacity(payload.actions.len() * 2);
    for &(key, label) in &payload.actions {
        flat_actions.push(key);
        flat_actions.push(label);
    }
    let image_path = payload
        .image_path
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let mut hints = HashMap::new();
    hints.insert("desktop-entry", Value::from("afar"));
    hints.insert("urgency", Value::from(payload.urgency));
    if let Some(image_path) = image_path.as_deref() {
        hints.insert("image-path", Value::from(image_path));
    }
    proxy
        .notify(
            "Afar",
            0,
            payload.icon,
            &payload.summary,
            &payload.body,
            &flat_actions,
            hints,
            -1,
        )
        .await
}

fn dispatch_notification(payload: NotificationPayload) {
    let sender = NOTIFIER.get_or_init(|| {
        let (send, recv) = async_channel::bounded(NOTIFICATION_QUEUE_CAPACITY);
        if let Err(error) = std::thread::Builder::new()
            .name("afar-screenshot-notify".to_owned())
            .spawn(move || futures_lite::future::block_on(notification_worker(recv)))
        {
            log::warn!("Failed to spawn screenshot notification worker: {error}");
        }
        send
    });
    if let Err(error) = sender.try_send(payload) {
        log::warn!("Dropping screenshot notification: {error}");
    }
}

enum WorkerEvent {
    Send(Option<NotificationPayload>),
    Action(Option<ActionInvoked>),
    Closed(Option<NotificationClosed>),
}

async fn notification_worker(recv: async_channel::Receiver<NotificationPayload>) {
    let mut notifier: Option<ActiveNotifier<'static>> = None;
    let mut tracked: VecDeque<(u32, PathBuf)> = VecDeque::new();

    loop {
        let event = match &mut notifier {
            Some(active) => {
                future::or(
                    async { WorkerEvent::Send(recv.recv().await.ok()) },
                    future::or(
                        async { WorkerEvent::Action(active.actions.next().await) },
                        async { WorkerEvent::Closed(active.closed.next().await) },
                    ),
                )
                .await
            }
            None => WorkerEvent::Send(recv.recv().await.ok()),
        };

        match event {
            WorkerEvent::Send(None) => break,
            WorkerEvent::Send(Some(payload)) => {
                if notifier.is_none() {
                    match connect_notifier().await {
                        Ok(connected) => notifier = Some(connected),
                        Err(error) => {
                            log::warn!("Failed to connect desktop notifications service: {error}");
                            continue;
                        }
                    }
                }
                let active = notifier.as_ref().unwrap();
                match send_notification(&active.proxy, &payload).await {
                    Ok(id) => {
                        if id != 0
                            && let Some(path) = payload.image_path
                        {
                            tracked.retain(|(existing, _)| *existing != id);
                            if tracked.len() >= MAX_TRACKED_NOTIFICATIONS {
                                tracked.pop_front();
                            }
                            tracked.push_back((id, path));
                        }
                    }
                    Err(error) => {
                        log::warn!("Failed to send screenshot notification: {error}");
                        notifier = None;
                    }
                }
            }
            WorkerEvent::Action(Some(signal)) => {
                let Ok(args) = signal.args() else {
                    continue;
                };
                let Some(path) = tracked
                    .iter()
                    .rfind(|(id, _)| *id == *args.id())
                    .map(|(_, path)| path.clone())
                else {
                    continue;
                };
                let connection = notifier.as_ref().map(|active| active.connection.clone());
                handle_notification_action(connection, args.action_key(), path).await;
            }
            WorkerEvent::Closed(Some(signal)) => {
                if let Ok(args) = signal.args() {
                    tracked.retain(|(id, _)| *id != *args.id());
                }
            }
            WorkerEvent::Action(None) | WorkerEvent::Closed(None) => {
                notifier = None;
            }
        }
    }
}

async fn handle_notification_action(
    connection: Option<Connection>,
    action_key: &str,
    path: PathBuf,
) {
    match action_key {
        "default" | "open" => {
            spawn_xdg_open(path.as_os_str());
        }
        "open-folder" => {
            let uri = path_to_file_uri(&path);
            let shown = if let Some(connection) = connection
                && let Ok(file_manager) = FileManager1Proxy::new(&connection).await
            {
                file_manager.show_items(&[uri.as_str()], "").await.is_ok()
            } else {
                false
            };
            if !shown {
                let directory = path.parent().unwrap_or(&path);
                spawn_xdg_open(directory.as_os_str());
            }
        }
        _ => {}
    }
}

fn spawn_xdg_open(target: &OsStr) {
    match Command::new("xdg-open")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("afar-xdg-open-reap".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(error) => log::warn!("Failed to launch xdg-open: {error}"),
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

pub(crate) fn save_captured_to_path(
    captured: CapturedScreenshot,
    explicit_path: Option<&Path>,
) -> io::Result<SavedScreenshot> {
    let bytes = captured.png.len();
    let path = match explicit_path {
        Some(path) => {
            if !path.is_absolute() || path.as_os_str().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Screenshot path must be a nonempty absolute path",
                ));
            }
            let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).ok_or_else(
                || io::Error::new(io::ErrorKind::InvalidInput, "Invalid screenshot target path"),
            )?;
            fs::create_dir_all(parent)?;
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let temp_path =
                parent.join(format!(".screenshot-{}-{seq}.tmp", std::process::id()));
            let mut temp_guard = TemporaryFile(None);
            let mut temp = File::options()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            temp_guard.0 = Some(temp_path.clone());
            temp.write_all(&captured.png)?;
            temp.flush()?;
            drop(temp);
            fs::rename(&temp_path, path)?;
            temp_guard.0 = None;
            path.to_path_buf()
        }
        None => {
            let dir = screenshot_directory()?;
            save_png(&dir, &captured.png)?
        }
    };
    Ok(SavedScreenshot {
        path,
        width: captured.width,
        height: captured.height,
        bytes,
    })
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

    #[test]
    fn notification_payloads_format_saved_copied_only_and_failed_states() {
        let home = Path::new("/home/alice");
        let saved = SavedScreenshot {
            path: home.join("Pictures/Screenshots/A&B<1>.png"),
            width: 1920,
            height: 1080,
            bytes: 4096,
        };
        let payload = NotificationPayload::saved(&saved, Some(home));
        assert_eq!(payload.summary, "Screenshot saved");
        assert_eq!(
            payload.body,
            "~/Pictures/Screenshots/A&amp;B&lt;1&gt;.png (1920\u{00d7}1080)\nCopied to clipboard"
        );
        assert_eq!(payload.icon, "camera-photo-symbolic");
        assert_eq!(payload.image_path.as_deref(), Some(saved.path.as_path()));
        assert_eq!(
            payload.actions,
            vec![("default", "Open"), ("open-folder", "Show in folder")]
        );
        assert_eq!(payload.urgency, 1);

        let error = io::Error::new(io::ErrorKind::PermissionDenied, "denied <read-only>");
        let copied = NotificationPayload::copied_only(800, 600, &error);
        assert_eq!(copied.summary, "Screenshot copied");
        assert!(copied.body.contains("Copied to clipboard (800\u{00d7}600)"));
        assert!(copied.body.contains("denied &lt;read-only&gt;"));
        assert_eq!(copied.image_path, None);
        assert!(copied.actions.is_empty());
        assert_eq!(copied.urgency, 1);

        let failed = NotificationPayload::failed(&error);
        assert_eq!(failed.summary, "Screenshot failed");
        assert_eq!(failed.body, "denied &lt;read-only&gt;");
        assert_eq!(failed.icon, "dialog-error-symbolic");
        assert_eq!(failed.image_path, None);
        assert!(failed.actions.is_empty());
        assert_eq!(failed.urgency, 2);
    }

    #[test]
    fn path_to_file_uri_percent_encodes_special_and_utf8_characters() {
        let uri = path_to_file_uri(Path::new("/home/alice/My Shots/a#b%20 截图.png"));
        assert_eq!(
            uri,
            "file:///home/alice/My%20Shots/a%23b%2520%20%E6%88%AA%E5%9B%BE.png"
        );
    }

    #[test]
    fn complete_capture_outcome_preserves_clipboard_when_save_directory_fails() {
        let mut server = WaylandServer::new().unwrap();
        let captured = CapturedScreenshot {
            png: b"png-bytes".to_vec(),
            width: 120,
            height: 80,
        };
        match complete_capture_outcome(
            &mut server,
            captured,
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "read-only",
            )),
        ) {
            CaptureOutcome::CopiedOnly {
                width,
                height,
                error,
            } => {
                assert_eq!((width, height), (120, 80));
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            }
            CaptureOutcome::Saved(_) => panic!("expected CopiedOnly on save failure"),
        }

        let dir = tempfile::tempdir().unwrap();
        let captured = CapturedScreenshot {
            png: b"png-saved".to_vec(),
            width: 320,
            height: 240,
        };
        match complete_capture_outcome(&mut server, captured, Ok(dir.path().to_path_buf())) {
            CaptureOutcome::Saved(saved) => {
                assert_eq!((saved.width, saved.height), (320, 240));
                assert_eq!(fs::read(&saved.path).unwrap(), b"png-saved");
            }
            CaptureOutcome::CopiedOnly { error, .. } => panic!("unexpected failure: {error}"),
        }
    }

    #[test]
    #[ignore = "requires dbus-run-session; uses an isolated bus"]
    fn send_notification_delivers_real_dbus_message_and_handles_open_folder_action() {
        use std::sync::mpsc;
        use std::time::Duration;

        const TEST_NAME: &str =
            "screenshot::tests::send_notification_delivers_real_dbus_message_and_handles_open_folder_action";
        const CHILD_ENV: &str = "AFAR_SCREENSHOT_DBUS_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let exe = std::env::current_exe().unwrap();
            let output = Command::new("dbus-run-session")
                .args(["--", exe.to_str().unwrap(), "--exact", TEST_NAME, "--ignored", "--nocapture"])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "dbus-run-session failed\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        struct MockNotifications {
            notified: mpsc::Sender<(String, String, String, Vec<String>, String, u8)>,
        }

        #[zbus::interface(name = "org.freedesktop.Notifications")]
        impl MockNotifications {
            #[allow(clippy::too_many_arguments)]
            fn notify(
                &self,
                app_name: String,
                _replaces_id: u32,
                _app_icon: String,
                summary: String,
                body: String,
                actions: Vec<String>,
                hints: HashMap<String, zbus::zvariant::OwnedValue>,
                _expire_timeout: i32,
            ) -> u32 {
                let image_path = hints
                    .get("image-path")
                    .and_then(|value| String::try_from(value.clone()).ok())
                    .unwrap_or_default();
                let urgency = hints
                    .get("urgency")
                    .and_then(|value| u8::try_from(value.clone()).ok())
                    .unwrap_or_default();
                let _ = self.notified.send((
                    app_name,
                    summary,
                    body,
                    actions,
                    image_path,
                    urgency,
                ));
                42
            }

            #[zbus(signal)]
            async fn action_invoked(
                emitter: &zbus::object_server::SignalEmitter<'_>,
                id: u32,
                action_key: &str,
            ) -> zbus::Result<()>;

            #[zbus(signal)]
            async fn notification_closed(
                emitter: &zbus::object_server::SignalEmitter<'_>,
                id: u32,
                reason: u32,
            ) -> zbus::Result<()>;
        }

        struct MockFileManager {
            shown: mpsc::Sender<Vec<String>>,
        }

        #[zbus::interface(name = "org.freedesktop.FileManager1")]
        impl MockFileManager {
            fn show_items(&self, uris: Vec<String>, _startup_id: String) {
                let _ = self.shown.send(uris);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let saved_dir = dir.path().join("Pictures/Screenshots");
        let (tx_notify, rx_notify) = mpsc::channel();
        let (tx_shown, rx_shown) = mpsc::channel();
        let (tx_ready, rx_ready) = mpsc::channel();
        let (tx_emit, rx_emit) = async_channel::bounded::<()>(1);

        let _bus_thread = std::thread::spawn(move || {
            futures_lite::future::block_on(async move {
                let conn = zbus::connection::Builder::session()
                    .unwrap()
                    .name("org.freedesktop.Notifications")
                    .unwrap()
                    .name("org.freedesktop.FileManager1")
                    .unwrap()
                    .serve_at(
                        "/org/freedesktop/Notifications",
                        MockNotifications {
                            notified: tx_notify,
                        },
                    )
                    .unwrap()
                    .serve_at(
                        "/org/freedesktop/FileManager1",
                        MockFileManager { shown: tx_shown },
                    )
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                tx_ready.send(()).unwrap();
                let iface = conn
                    .object_server()
                    .interface::<_, MockNotifications>("/org/freedesktop/Notifications")
                    .await
                    .unwrap();
                if rx_emit.recv().await.is_ok() {
                    MockNotifications::action_invoked(iface.signal_emitter(), 42, "open-folder")
                        .await
                        .unwrap();
                    MockNotifications::notification_closed(iface.signal_emitter(), 42, 2)
                        .await
                        .unwrap();
                }
                std::future::pending::<()>().await;
            });
        });
        rx_ready.recv_timeout(Duration::from_secs(5)).unwrap();

        let mut server = WaylandServer::new().unwrap();
        let captured = CapturedScreenshot {
            png: b"png-live-bus".to_vec(),
            width: 640,
            height: 360,
        };
        let saved = match complete_capture_outcome(&mut server, captured, Ok(saved_dir)) {
            CaptureOutcome::Saved(saved) => saved,
            CaptureOutcome::CopiedOnly { error, .. } => panic!("unexpected failure: {error}"),
        };
        let expected_path = saved.path.clone();
        dispatch_notification(NotificationPayload::saved(&saved, None));

        let msg = rx_notify.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(msg.0, "Afar");
        assert_eq!(msg.1, "Screenshot saved");
        assert!(msg.2.contains("640\u{00d7}360"));
        assert!(msg.2.contains("Copied to clipboard"));
        assert_eq!(msg.3, ["default", "Open", "open-folder", "Show in folder"]);
        assert_eq!(PathBuf::from(&msg.4), expected_path);
        assert_eq!(msg.5, 1);

        std::thread::sleep(Duration::from_millis(50));
        tx_emit.try_send(()).unwrap();
        let uris = rx_shown.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(uris, [path_to_file_uri(&expected_path)]);
    }
}
