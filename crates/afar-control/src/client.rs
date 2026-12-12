use std::{
    collections::VecDeque,
    fmt, fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use rustix::{
    net::{
        AddressFamily, SocketAddrUnix, SocketFlags, SocketType, socket_with,
        sockopt::socket_peercred,
    },
    process::geteuid,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    Failure, Hello,
    protocol::{REQUEST_LIMIT, RESPONSE_LIMIT, encode, unique_json},
};

#[derive(Debug)]
pub enum ClientError {
    Transport(io::Error),
    Server(Failure),
}
impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Transport(error)
    }
}
impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(f),
            Self::Server(error) => write!(f, "{}: {}", error.code, error.message),
        }
    }
}
impl std::error::Error for ClientError {}

pub fn default_runtime_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let fallback = PathBuf::from(format!("/run/user/{}", geteuid().as_raw()));
    fallback.is_dir().then_some(fallback)
}

pub fn select_endpoint(
    explicit: Option<PathBuf>,
    ambient: Option<PathBuf>,
    runtime: Option<PathBuf>,
) -> io::Result<PathBuf> {
    let explicit = explicit.filter(|path| !path.as_os_str().is_empty());
    let ambient = ambient.filter(|path| !path.as_os_str().is_empty());
    let runtime = runtime.filter(|path| !path.as_os_str().is_empty());
    if let Some(path) = explicit.or(ambient) {
        return Ok(path);
    }
    let runtime =
        runtime.ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is required to discover Afar"))?;
    let mut live = Vec::new();
    let mut denied = Vec::new();
    let probe = |path: &Path, live: &mut Vec<PathBuf>, denied: &mut Vec<PathBuf>| -> io::Result<()> {
        match connect(path) {
            Ok(stream) if socket_peercred(&stream)?.uid == geteuid() => live.push(path.to_path_buf()),
            Ok(_) => (),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(rustix::io::Errno::INPROGRESS.raw_os_error()) =>
            {
                live.push(path.to_path_buf())
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                denied.push(path.to_path_buf())
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    };
    for entry in fs::read_dir(&runtime)? {
        let entry = entry?;
        let entry_path = entry.path();
        if !entry_path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(session) = name.to_str().and_then(|name| name.strip_prefix("afar-")) else {
            continue;
        };
        if session.len() != 32
            || !session
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            continue;
        }
        probe(&entry_path.join("control.sock"), &mut live, &mut denied)?;
    }
    if live.is_empty() {
        let direct = runtime.join("control.sock");
        if direct.exists() {
            probe(&direct, &mut live, &mut denied)?;
        }
    }
    live.sort();
    denied.sort();
    match live.len() {
        0 if !denied.is_empty() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "Permission denied connecting to Afar control socket(s): {}",
                denied
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("No running Afar instance under {}", runtime.display()),
        )),
        1 => Ok(live.pop().unwrap()),
        _ => Err(io::Error::other(format!(
            "Multiple Afar instances; select --socket:\n{}",
            live.iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        ))),
    }
}

fn connect(path: &Path) -> io::Result<UnixStream> {
    // A full Unix listen queue must not hang endpoint discovery or CLI startup.
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    rustix::net::connect(&fd, &SocketAddrUnix::new(path)?)?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(false)?;
    Ok(stream)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DesktopEvent {
    pub revision: String,
    pub changes: Vec<Value>,
}

#[derive(Deserialize)]
struct EventFrame {
    v: u32,
    event: String,
    data: DesktopEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", content = "data")]
pub enum ShortcutEvent {
    #[serde(rename = "shortcut.activated")]
    Activated { id: String, timestamp: String },
    #[serde(rename = "shortcut.deactivated")]
    Deactivated { id: String, timestamp: String },
    #[serde(rename = "shortcut.revoked")]
    Revoked { id: String, reason: String },
}

#[derive(Debug, Deserialize)]
pub struct SwitcherSession {
    pub id: String,
    pub output: String,
    pub windows: Vec<String>,
    pub selected: String,
}

#[derive(Debug, Deserialize)]
pub struct SwitcherEvent {
    pub session: Option<SwitcherSession>,
}

pub enum Notification {
    Desktop(DesktopEvent),
    Shortcut(ShortcutEvent),
    Switcher(SwitcherEvent),
}

pub struct Client {
    stream: BufReader<UnixStream>,
    next_id: u64,
    revision: Option<u64>,
    shortcuts: bool,
    switcher: bool,
    notifications: VecDeque<Notification>,
}

impl Client {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let stream = connect(path)?;
        if socket_peercred(&stream)?.uid != geteuid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Control endpoint belongs to another user",
            ));
        }
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        Ok(Self {
            stream: BufReader::new(stream),
            next_id: 0,
            revision: None,
            shortcuts: false,
            switcher: false,
            notifications: VecDeque::new(),
        })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, ClientError> {
        if self.revision.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Use call_with_events on a subscribed connection",
            )
            .into());
        }
        self.call_with_events(method, params, |_| {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Event arrived before a subscription snapshot",
            ))
        })
    }

    pub fn call_with_events(
        &mut self,
        method: &str,
        params: Value,
        mut event: impl FnMut(DesktopEvent) -> io::Result<()>,
    ) -> Result<Value, ClientError> {
        self.stream
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)))?;
        let result = self.exchange(method, params, &mut event);
        self.stream.get_ref().set_read_timeout(
            if self.revision.is_some() || self.shortcuts || self.switcher {
                None
            } else {
                Some(Duration::from_secs(5))
            },
        )?;
        result
    }

    fn exchange(
        &mut self,
        method: &str,
        params: Value,
        event: &mut impl FnMut(DesktopEvent) -> io::Result<()>,
    ) -> Result<Value, ClientError> {
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("request counter exhausted");
        let id = self.next_id.to_string();
        let request = serde_json::json!({"v":1,"id":id,"method":method,"params":params});
        self.stream
            .get_mut()
            .write_all(&encode(&request, REQUEST_LIMIT)?)?;
        let invalid = invalid_response;
        loop {
            let mut object = self.read_frame()?;
            if object.contains_key("event") {
                match self.notification(object)? {
                    Notification::Desktop(change) => event(change)?,
                    notice => {
                        if self.notifications.len() == 256 {
                            return Err(io::Error::other(
                                "Too many notifications before a control reply",
                            )
                            .into());
                        }
                        self.notifications.push_back(notice);
                    }
                }
                continue;
            }
            let correlated = object.get("id").and_then(Value::as_str) == Some(&id);
            let uncorrelated_error =
                object.get("id") == Some(&Value::Null) && object.contains_key("error");
            let has_result = object.contains_key("result");
            let has_error = object.contains_key("error");
            if object.get("v").and_then(Value::as_u64) != Some(1)
                || (!correlated && !uncorrelated_error)
                || has_result == has_error
            {
                return Err(invalid().into());
            }
            if let Some(result) = object.remove("result") {
                if method == "events.subscribe" {
                    if self.revision.is_some() {
                        return Err(invalid().into());
                    }
                    self.revision = Some(counter(
                        result
                            .get("revision")
                            .and_then(Value::as_str)
                            .ok_or_else(invalid)?,
                    )?);
                }
                if method == "shortcuts.register" {
                    self.shortcuts = true;
                }
                if method == "switcher.set_presenter" {
                    self.switcher = result
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .ok_or_else(invalid)?;
                }
                return Ok(result);
            }
            let error = object.remove("error").ok_or_else(invalid)?;
            if !error.as_object().is_some_and(|error| {
                ["code", "message", "data"]
                    .iter()
                    .all(|key| error.contains_key(*key))
            }) {
                return Err(invalid().into());
            }
            let error: Failure = serde_json::from_value(error).map_err(|_| invalid())?;
            return Err(ClientError::Server(error));
        }
    }

    fn read_frame(&mut self) -> Result<Map<String, Value>, ClientError> {
        let invalid = invalid_response;
        let mut bytes = Vec::new();
        (&mut self.stream)
            .take(RESPONSE_LIMIT as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if bytes.len() > RESPONSE_LIMIT || bytes.last() != Some(&b'\n') {
            return Err(invalid().into());
        }
        let Value::Object(object) = unique_json(&bytes).map_err(|_| invalid())? else {
            return Err(invalid().into());
        };
        Ok(object)
    }

    pub fn subscribe(&mut self) -> Result<Value, ClientError> {
        self.call("events.subscribe", serde_json::json!({}))
    }

    pub fn next_event(&mut self) -> Result<DesktopEvent, ClientError> {
        if self.revision.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Connection is not subscribed",
            )
            .into());
        }
        let object = self.read_frame()?;
        self.event(object)
    }

    fn event(&mut self, object: Map<String, Value>) -> Result<DesktopEvent, ClientError> {
        if has_response_keys(&object) {
            return Err(invalid_response().into());
        }
        let frame: EventFrame =
            serde_json::from_value(Value::Object(object)).map_err(|_| invalid_response())?;
        let revision = counter(&frame.data.revision)?;
        if frame.v != 1
            || frame.event != "desktop.changed"
            || frame.data.changes.is_empty()
            || self.revision.and_then(|previous| previous.checked_add(1)) != Some(revision)
        {
            return Err(invalid_response().into());
        }
        self.revision = Some(revision);
        Ok(frame.data)
    }

    /// Read notifications when a connection uses multiple interfaces.
    pub fn next_notification(&mut self) -> Result<Notification, ClientError> {
        if let Some(notice) = self.notifications.pop_front() {
            return Ok(notice);
        }
        let object = self.read_frame()?;
        self.notification(object)
    }

    fn notification(&mut self, object: Map<String, Value>) -> Result<Notification, ClientError> {
        match object.get("event").and_then(Value::as_str) {
            Some("switcher.changed") => Self::switcher_event(object).map(Notification::Switcher),
            Some(event) if event.starts_with("shortcut.") => {
                Self::shortcut_event(object).map(Notification::Shortcut)
            }
            _ => self.event(object).map(Notification::Desktop),
        }
    }

    pub fn next_shortcut_event(&mut self) -> Result<ShortcutEvent, ClientError> {
        match self.next_notification()? {
            Notification::Shortcut(event) => Ok(event),
            _ => Err(invalid_response().into()),
        }
    }

    fn switcher_event(mut object: Map<String, Value>) -> Result<SwitcherEvent, ClientError> {
        let invalid = invalid_response;
        if has_response_keys(&object) || object.remove("v").and_then(|v| v.as_u64()) != Some(1) {
            return Err(invalid().into());
        }
        let data = object.remove("data").ok_or_else(invalid)?;
        if data.get("session").is_none() {
            return Err(invalid().into());
        }
        let event: SwitcherEvent = serde_json::from_value(data).map_err(|_| invalid())?;
        if let Some(session) = &event.session {
            counter(&session.id)?;
            if !session.windows.contains(&session.selected) {
                return Err(invalid().into());
            }
        }
        Ok(event)
    }

    fn shortcut_event(mut object: Map<String, Value>) -> Result<ShortcutEvent, ClientError> {
        if has_response_keys(&object)
            || object.remove("v").and_then(|v| v.as_u64()) != Some(1)
        {
            return Err(invalid_response().into());
        }
        let event: ShortcutEvent =
            serde_json::from_value(Value::Object(object)).map_err(|_| invalid_response())?;
        let (id, timestamp) = match &event {
            ShortcutEvent::Activated { id, timestamp }
            | ShortcutEvent::Deactivated { id, timestamp } => (id, Some(timestamp)),
            ShortcutEvent::Revoked { id, reason } if reason == "configuration_conflict" => {
                (id, None)
            }
            _ => return Err(invalid_response().into()),
        };
        if id.is_empty() || id.len() > 128 || id.contains('\0') {
            return Err(invalid_response().into());
        }
        if let Some(timestamp) = timestamp {
            let value: u64 = timestamp.parse().map_err(|_| invalid_response())?;
            if value.to_string() != *timestamp {
                return Err(invalid_response().into());
            }
        }
        Ok(event)
    }

    pub fn hello(&mut self) -> Result<Hello, ClientError> {
        let value = self.call("hello", serde_json::json!({}))?;
        let hello: Hello = serde_json::from_value(value)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if hello.protocol != 1
            || hello.session.len() != 32
            || !hello
                .session
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid hello session").into());
        }
        Ok(hello)
    }

    pub fn gpu_get(&mut self) -> Result<Value, ClientError> {
        self.call("gpu.get", serde_json::json!({}))
    }

    pub fn gpu_set_mode(
        &mut self,
        mode: crate::GpuMode,
        persist: bool,
        render_device: Option<Option<&Path>>,
    ) -> Result<Value, ClientError> {
        let mut params = Map::new();
        params.insert("mode".into(), serde_json::to_value(mode).unwrap());
        params.insert("persist".into(), Value::Bool(persist));
        if let Some(render_device) = render_device {
            params.insert(
                "render_device".into(),
                match render_device {
                    Some(path) => Value::String(path.to_string_lossy().into_owned()),
                    None => Value::Null,
                },
            );
        }
        self.call("gpu.set_mode", Value::Object(params))
    }
}

fn has_response_keys(object: &Map<String, Value>) -> bool {
    object.contains_key("id")
        || object.contains_key("result")
        || object.contains_key("error")
}

fn invalid_response() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid control response")
}
fn counter(value: &str) -> io::Result<u64> {
    let counter = value.parse::<u64>().map_err(|_| invalid_response())?;
    if counter == 0 || counter.to_string() != value {
        return Err(invalid_response());
    }
    Ok(counter)
}
