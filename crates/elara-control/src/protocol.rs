use std::{
    fmt,
    io::{self, Write},
};

use serde::{
    Deserialize, Serialize,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};

pub(crate) const REQUEST_LIMIT: usize = 64 * 1024;
pub(crate) const RESPONSE_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    Nested,
    Direct,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub protocol: u32,
    pub session: String,
    pub backend: Backend,
    pub actions: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub data: Option<Value>,
}

impl Failure {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            data: None,
        }
    }
}

pub type Reply = Result<Value, Failure>;

#[derive(Debug)]
pub struct Request {
    pub id: String,
    pub method: String,
    pub params: Map<String, Value>,
}

pub(crate) struct Rejection {
    pub id: Option<String>,
    pub failure: Failure,
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

impl Request {
    pub(crate) fn parse(frame: &[u8]) -> Result<Self, Rejection> {
        let invalid = |id, message: &str| Rejection {
            id,
            failure: Failure::new("invalid_request", message),
        };
        let value = unique_json(frame)
            .map_err(|_| invalid(None, "Expected one JSON object with unique keys"))?;
        let Value::Object(mut object) = value else {
            return Err(invalid(None, "Request must be an object"));
        };
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_id(id))
            .map(str::to_owned);
        if object.len() != 4
            || !["v", "id", "method", "params"]
                .iter()
                .all(|key| object.contains_key(*key))
        {
            return Err(invalid(id, "Expected exactly v, id, method and params"));
        }
        let Some(id) = id else {
            return Err(invalid(None, "Invalid request ID"));
        };
        let version = &object["v"];
        if !version.is_i64() && !version.is_u64() {
            return Err(invalid(Some(id), "Protocol version must be an integer"));
        }
        if version.as_u64() != Some(1) {
            return Err(Rejection {
                id: Some(id),
                failure: Failure::new("unsupported_version", "Expected protocol version 1"),
            });
        }
        let Value::String(method) = object.remove("method").unwrap() else {
            return Err(invalid(Some(id), "Method must be a string"));
        };
        let Value::Object(params) = object.remove("params").unwrap() else {
            return Err(invalid(Some(id), "Params must be an object"));
        };
        Ok(Self { id, method, params })
    }
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Json;
        impl<'de> Visitor<'de> for Json {
            type Value = Unique;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Unique, E> {
                serde_json::Number::from_f64(value)
                    .map(|n| Unique(n.into()))
                    .ok_or_else(|| E::custom("Invalid number"))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_string<E: de::Error>(self, value: String) -> Result<Unique, E> {
                Ok(Unique(value.into()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
                let mut values = Vec::new();
                while let Some(Unique(value)) = seq.next_element()? {
                    values.push(value);
                }
                Ok(Unique(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
                let mut values = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.contains_key(&key) {
                        return Err(de::Error::custom("Duplicate object key"));
                    }
                    let Unique(value) = map.next_value()?;
                    values.insert(key, value);
                }
                Ok(Unique(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(Json)
    }
}

pub(crate) fn unique_json(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice::<Unique>(bytes).map(|value| value.0)
}

struct Frame {
    bytes: Vec<u8>,
    limit: usize,
}
impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("Control frame exceeds its size limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encode(value: &Value, limit: usize) -> io::Result<Vec<u8>> {
    let mut frame = Frame {
        bytes: Vec::new(),
        limit: limit - 1,
    };
    serde_json::to_writer(&mut frame, value).map_err(io::Error::other)?;
    frame.bytes.push(b'\n');
    Ok(frame.bytes)
}

pub(crate) fn response(id: Option<&str>, reply: Reply) -> Value {
    match reply {
        Ok(result) => serde_json::json!({"v":1,"id":id,"result":result}),
        Err(error) => serde_json::json!({"v":1,"id":id,"error":error}),
    }
}
