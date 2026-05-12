use byteorder::{BigEndian, ReadBytesExt};
use std::collections::HashMap;
use std::io::{Cursor, Read};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Connect {
        transaction_id: f64,
        app: String,
    },
    Call {
        transaction_id: f64,
        procedure_name: String,
    },
    Close,
    ReleaseStream {
        transaction_id: f64,
        stream_name: String,
    },
    FCPublish {
        transaction_id: f64,
        stream_name: String,
    },
    FCUnpublish {
        transaction_id: f64,
        stream_name: String,
    },
    CreateStream {
        transaction_id: f64,
    },
    Publish {
        transaction_id: f64,
        stream_name: String,
        stream_query: Option<String>, // 流的query参数
        publishing_type: String,
    },
    Play {
        transaction_id: f64,
        stream_name: String,
        stream_query: Option<String>, // 流的query参数
        start: Option<f64>,
        duration: Option<f64>,
        reset: Option<bool>,
    },
    Play2 {
        transaction_id: f64,
        stream_name: Option<String>,
    },
    DeleteStream {
        stream_id: Option<u32>,
    },
    CloseStream,
    ReceiveAudio {
        enabled: bool,
    },
    ReceiveVideo {
        enabled: bool,
    },
    Seek {
        offset_ms: u32,
    },
    Pause {
        pause: bool,
        position_ms: u32,
    },
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Amf0Value {
    Number(f64),
    Boolean(bool),
    String(String),
    Object(HashMap<String, Amf0Value>),
    EcmaArray(HashMap<String, Amf0Value>),
    StrictArray(Vec<Amf0Value>),
    Null,
}

/// 解析query字符串
fn parse_query_string(query: &str) -> HashMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

pub fn parse_command_message(message_type_id: u8, payload: &[u8]) -> Option<Command> {
    let payload = if message_type_id == super::chunk::MSG_COMMAND_AMF3 {
        payload.get(1..)?
    } else {
        payload
    };

    let mut cur = Cursor::new(payload);
    let command_name = match read_value(&mut cur)? {
        Amf0Value::String(value) => value,
        _ => return None,
    };

    let transaction_id = match read_value(&mut cur) {
        Some(Amf0Value::Number(value)) => value,
        _ => 0.0,
    };

    match command_name.as_str() {
        "connect" => {
            let props = read_value(&mut cur)?;
            let app = get_object_string(&props, "app")?.to_string();
            Some(Command::Connect {
                transaction_id,
                app,
            })
        }
        "call" => {
            consume_optional_command_object(&mut cur);
            let procedure_name = read_string_argument(&mut cur)?;
            Some(Command::Call {
                transaction_id,
                procedure_name,
            })
        }
        "close" => Some(Command::Close),
        "releaseStream" => {
            let _ = read_value(&mut cur)?;
            let stream_name = read_string_argument(&mut cur)?;
            Some(Command::ReleaseStream {
                transaction_id,
                stream_name,
            })
        }
        "FCPublish" => {
            let _ = read_value(&mut cur)?;
            let stream_name = read_string_argument(&mut cur)?;
            Some(Command::FCPublish {
                transaction_id,
                stream_name,
            })
        }
        "FCUnpublish" => {
            let _ = read_value(&mut cur)?;
            let stream_name = read_string_argument(&mut cur)?;
            Some(Command::FCUnpublish {
                transaction_id,
                stream_name,
            })
        }
        "createStream" => Some(Command::CreateStream { transaction_id }),
        "publish" => {
            let _ = read_value(&mut cur)?;
            let stream_name_raw = read_string_argument(&mut cur)?;

            let publishing_type =
                read_string_argument(&mut cur).unwrap_or_else(|| "live".to_string());

            let (stream_name, stream_query) = if let Some(pos) = stream_name_raw.find('?') {
                let name = stream_name_raw[..pos].to_string();
                let query_string = stream_name_raw[pos + 1..].to_string();
                let query_params = parse_query_string(&query_string);
                if let Some(token) = query_params.get("token") {
                    tracing::debug!("Extracted token from publish command token={}", token);
                }
                (name, Some(query_string))
            } else {
                (stream_name_raw, None)
            };
            Some(Command::Publish {
                transaction_id,
                stream_name,
                stream_query,
                publishing_type,
            })
        }
        "play" => {
            let _ = read_value(&mut cur)?;
            let stream_name_raw = read_string_argument(&mut cur)?;
            let start = read_number_argument(&mut cur);
            let duration = read_number_argument(&mut cur);
            let reset = read_bool_argument(&mut cur);
            // 分离stream_name和query参数
            let (stream_name, stream_query) = if let Some(pos) = stream_name_raw.find('?') {
                let name = stream_name_raw[..pos].to_string();
                let query = stream_name_raw[pos + 1..].to_string();
                (name, Some(query))
            } else {
                (stream_name_raw, None)
            };

            Some(Command::Play {
                transaction_id,
                stream_name,
                stream_query,
                start,
                duration,
                reset,
            })
        }
        "play2" => {
            consume_optional_command_object(&mut cur);
            let options = read_value(&mut cur)?;
            let stream_name = get_object_string(&options, "streamName").map(str::to_string);
            Some(Command::Play2 {
                transaction_id,
                stream_name,
            })
        }
        "deleteStream" => {
            consume_optional_command_object(&mut cur);
            Some(Command::DeleteStream {
                stream_id: read_number_argument(&mut cur).map(|value| value as u32),
            })
        }
        "closeStream" => Some(Command::CloseStream),
        "receiveAudio" => {
            consume_optional_command_object(&mut cur);
            Some(Command::ReceiveAudio {
                enabled: read_bool_argument(&mut cur).unwrap_or(true),
            })
        }
        "receiveVideo" => {
            consume_optional_command_object(&mut cur);
            Some(Command::ReceiveVideo {
                enabled: read_bool_argument(&mut cur).unwrap_or(true),
            })
        }
        "seek" => {
            consume_optional_command_object(&mut cur);
            Some(Command::Seek {
                offset_ms: read_number_argument(&mut cur).unwrap_or_default() as u32,
            })
        }
        "pause" => {
            consume_optional_command_object(&mut cur);
            Some(Command::Pause {
                pause: read_bool_argument(&mut cur).unwrap_or(false),
                position_ms: read_number_argument(&mut cur).unwrap_or_default() as u32,
            })
        }
        _ => Some(Command::Unknown),
    }
}

pub fn encode_values(values: &[Amf0Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        encode_value(value, &mut out);
    }
    out
}

pub fn decode_values(payload: &[u8]) -> Vec<Amf0Value> {
    let mut cur = Cursor::new(payload);
    let mut values = Vec::new();
    while (cur.position() as usize) < payload.len() {
        let position = cur.position();
        match read_value(&mut cur) {
            Some(value) => values.push(value),
            None => {
                cur.set_position(position);
                break;
            }
        }
    }
    values
}

fn encode_value(value: &Amf0Value, out: &mut Vec<u8>) {
    match value {
        Amf0Value::Number(number) => {
            out.push(0x00);
            out.extend_from_slice(&number.to_be_bytes());
        }
        Amf0Value::Boolean(boolean) => {
            out.push(0x01);
            out.push(u8::from(*boolean));
        }
        Amf0Value::String(string) => {
            out.push(0x02);
            out.extend_from_slice(&(string.len() as u16).to_be_bytes());
            out.extend_from_slice(string.as_bytes());
        }
        Amf0Value::Object(object) => {
            out.push(0x03);
            for (key, value) in object {
                out.extend_from_slice(&(key.len() as u16).to_be_bytes());
                out.extend_from_slice(key.as_bytes());
                encode_value(value, out);
            }
            out.extend_from_slice(&[0x00, 0x00, 0x09]);
        }
        Amf0Value::EcmaArray(object) => {
            out.push(0x08);
            out.extend_from_slice(&(object.len() as u32).to_be_bytes());
            for (key, value) in object {
                out.extend_from_slice(&(key.len() as u16).to_be_bytes());
                out.extend_from_slice(key.as_bytes());
                encode_value(value, out);
            }
            out.extend_from_slice(&[0x00, 0x00, 0x09]);
        }
        Amf0Value::StrictArray(items) => {
            out.push(0x0A);
            out.extend_from_slice(&(items.len() as u32).to_be_bytes());
            for item in items {
                encode_value(item, out);
            }
        }
        Amf0Value::Null => out.push(0x05),
    }
}

fn read_value(cur: &mut Cursor<&[u8]>) -> Option<Amf0Value> {
    match read_byte(cur)? {
        0x00 => Some(Amf0Value::Number(
            ReadBytesExt::read_f64::<BigEndian>(cur).ok()?,
        )),
        0x01 => Some(Amf0Value::Boolean(read_byte(cur)? != 0)),
        0x02 => Some(Amf0Value::String(read_utf8(cur)?)),
        0x03 => Some(Amf0Value::Object(read_object(cur)?)),
        0x05 => Some(Amf0Value::Null),
        0x08 => {
            let _ = ReadBytesExt::read_u32::<BigEndian>(cur).ok()?;
            Some(Amf0Value::EcmaArray(read_object(cur)?))
        }
        0x0A => {
            let count = ReadBytesExt::read_u32::<BigEndian>(cur).ok()? as usize;
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(read_value(cur)?);
            }
            Some(Amf0Value::StrictArray(items))
        }
        _ => None,
    }
}

fn read_object(cur: &mut Cursor<&[u8]>) -> Option<HashMap<String, Amf0Value>> {
    let mut map = HashMap::new();
    loop {
        if is_object_end(cur) {
            cur.set_position(cur.position() + 3);
            break;
        }
        let key = read_utf8(cur)?;
        let value = read_value(cur)?;
        map.insert(key, value);
    }
    Some(map)
}

fn is_object_end(cur: &Cursor<&[u8]>) -> bool {
    let pos = cur.position() as usize;
    cur.get_ref()
        .get(pos..)
        .map(|remaining| remaining.starts_with(&[0x00, 0x00, 0x09]))
        .unwrap_or(false)
}

fn read_utf8(cur: &mut Cursor<&[u8]>) -> Option<String> {
    let len = ReadBytesExt::read_u16::<BigEndian>(cur).ok()? as usize;
    let remaining = cur.get_ref().len().checked_sub(cur.position() as usize)?;
    if len > remaining {
        return None;
    }
    let mut buf = vec![0u8; len];
    Read::read_exact(cur, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn read_byte(cur: &mut Cursor<&[u8]>) -> Option<u8> {
    let mut buf = [0u8; 1];
    Read::read_exact(cur, &mut buf).ok()?;
    Some(buf[0])
}

fn read_string_argument(cur: &mut Cursor<&[u8]>) -> Option<String> {
    match read_value(cur)? {
        Amf0Value::String(value) => Some(value),
        Amf0Value::Null => None,
        _ => None,
    }
}

fn read_number_argument(cur: &mut Cursor<&[u8]>) -> Option<f64> {
    match read_value(cur)? {
        Amf0Value::Number(value) => Some(value),
        Amf0Value::Null => None,
        _ => None,
    }
}

fn read_bool_argument(cur: &mut Cursor<&[u8]>) -> Option<bool> {
    match read_value(cur)? {
        Amf0Value::Boolean(value) => Some(value),
        Amf0Value::Number(value) => Some(value != 0.0),
        Amf0Value::Null => None,
        _ => None,
    }
}

fn consume_optional_command_object(cur: &mut Cursor<&[u8]>) {
    let position = cur.position();
    match read_value(cur) {
        Some(Amf0Value::Null | Amf0Value::Object(_) | Amf0Value::EcmaArray(_)) => {}
        Some(_) | None => cur.set_position(position),
    }
}

fn get_object_string<'a>(value: &'a Amf0Value, key: &str) -> Option<&'a str> {
    match value {
        Amf0Value::Object(values) | Amf0Value::EcmaArray(values) => match values.get(key) {
            Some(Amf0Value::String(value)) => Some(value.as_str()),
            _ => None,
        },
        _ => None,
    }
}
