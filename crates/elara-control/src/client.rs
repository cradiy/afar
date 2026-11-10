use std::{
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

pub fn select_endpoint(
    explicit: Option<PathBuf>,
    ambient: Option<PathBuf>,
    runtime: Option<PathBuf>,
) -> io::Result<PathBuf> {
    if let Some(path) = explicit.or(ambient) {
        return Ok(path);
    }
    let runtime =
        runtime.ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is required to discover Elara"))?;
    let mut live = Vec::new();
    for entry in fs::read_dir(&runtime)? {
        let entry = entry?;
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => (),
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
        let name = entry.file_name();
        let Some(session) = name.to_str().and_then(|name| name.strip_prefix("elara-")) else {
            continue;
        };
        if session.len() != 32
            || !session
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            continue;
        }
        let path = entry.path().join("control.sock");
        match connect(&path) {
            Ok(stream) if socket_peercred(&stream)?.uid == geteuid() => live.push(path),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => live.push(path),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::PermissionDenied
                ) => {}
            Err(error) => return Err(error),
        }
    }
    live.sort();
    match live.len() {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("No running Elara instance under {}", runtime.display()),
        )),
        1 => Ok(live.pop().unwrap()),
        _ => Err(io::Error::other(format!(
            "Multiple Elara instances; select --socket:\n{}",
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
#[serde(deny_unknown_fields)]
pub struct DesktopEvent {
    pub revision: String,
    pub changes: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventFrame {
    v: u32,
    event: String,
    data: DesktopEvent,
}

pub struct Client {
    stream: BufReader<UnixStream>,
    next_id: u64,
    revision: Option<u64>,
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
        self.stream
            .get_ref()
            .set_read_timeout(if self.revision.is_some() {
                None
            } else {
                Some(Duration::from_secs(5))
            })?;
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
                event(self.event(object)?)?;
                continue;
            }
            let correlated = object.get("id").and_then(Value::as_str) == Some(&id);
            let uncorrelated_error =
                object.get("id") == Some(&Value::Null) && object.contains_key("error");
            if object.len() != 3
                || object.get("v").and_then(Value::as_u64) != Some(1)
                || (!correlated && !uncorrelated_error)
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
                return Ok(result);
            }
            let error = object.remove("error").ok_or_else(invalid)?;
            if !error.as_object().is_some_and(|error| {
                error.len() == 3
                    && ["code", "message", "data"]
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
