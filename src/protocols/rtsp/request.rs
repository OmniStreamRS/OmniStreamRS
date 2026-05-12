use anyhow::bail;
use std::collections::HashMap;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtspRequest {
    pub method: String,
    pub uri: String,
    pub version: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtspMessage {
    Request(RtspRequest),
    Interleaved { channel: u8, payload: Vec<u8> },
}

impl RtspRequest {
    pub fn cseq(&self) -> Option<&str> {
        self.header("cseq")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

pub async fn read_message<R>(reader: &mut R) -> anyhow::Result<Option<RtspMessage>>
where
    R: AsyncBufRead + Unpin,
{
    let first = loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(None);
        }
        if available[0].is_ascii_whitespace() {
            reader.consume(1);
            continue;
        }
        break available[0];
    };

    if first == b'$' {
        let mut header = [0; 4];
        reader.read_exact(&mut header).await?;
        let len = u16::from_be_bytes([header[2], header[3]]) as usize;
        let mut payload = vec![0; len];
        reader.read_exact(&mut payload).await?;
        return Ok(Some(RtspMessage::Interleaved {
            channel: header[1],
            payload,
        }));
    }

    read_request(reader)
        .await
        .map(|request| request.map(RtspMessage::Request))
}

pub async fn read_request<R>(reader: &mut R) -> anyhow::Result<Option<RtspRequest>>
where
    R: AsyncBufRead + Unpin,
{
    let mut request_line = String::new();
    loop {
        request_line.clear();
        let read = reader.read_line(&mut request_line).await?;
        if read == 0 {
            return Ok(None);
        }
        if !request_line.trim().is_empty() {
            break;
        }
    }

    let mut parts = request_line
        .trim_end_matches(['\r', '\n'])
        .split_whitespace();
    let Some(method) = parts.next() else {
        bail!("RTSP request missing method");
    };
    let Some(uri) = parts.next() else {
        bail!("RTSP request missing uri");
    };
    let Some(version) = parts.next() else {
        bail!("RTSP request missing version");
    };

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            bail!("RTSP connection closed while reading headers");
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(
                name.trim().to_ascii_lowercase(),
                value.trim_start().to_string(),
            );
        }
    }

    let body_len = headers
        .get("content-length")
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = vec![0; body_len];
    if body_len > 0 {
        reader.read_exact(&mut body).await?;
    }

    Ok(Some(RtspRequest {
        method: method.to_ascii_uppercase(),
        uri: uri.to_string(),
        version: version.to_string(),
        headers,
        body,
    }))
}

#[cfg(test)]
mod tests {
    use super::{read_message, read_request, RtspMessage};
    use tokio::io::BufReader;

    #[tokio::test]
    async fn parses_request_and_headers_case_insensitively() {
        let raw = b"DESCRIBE rtsp://127.0.0.1/live/test RTSP/1.0\r\nCSeq: 7\r\nAccept: application/sdp\r\n\r\n";
        let mut reader = BufReader::new(&raw[..]);
        let request = read_request(&mut reader)
            .await
            .expect("request read")
            .expect("request present");

        assert_eq!(request.method, "DESCRIBE");
        assert_eq!(request.cseq(), Some("7"));
        assert_eq!(request.header("ACCEPT"), Some("application/sdp"));
    }

    #[tokio::test]
    async fn parses_interleaved_frame() {
        let raw = b"$\x02\0\x03abc";
        let mut reader = BufReader::new(&raw[..]);
        let message = read_message(&mut reader)
            .await
            .expect("message read")
            .expect("message present");

        assert_eq!(
            message,
            RtspMessage::Interleaved {
                channel: 2,
                payload: b"abc".to_vec()
            }
        );
    }
}
