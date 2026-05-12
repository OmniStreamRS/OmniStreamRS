#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RtspTransportPreference {
    Tcp,
    Udp,
}

pub(super) fn transport_preference_from_uri(uri: &str) -> Option<RtspTransportPreference> {
    let query = if uri.starts_with("rtsp://") {
        url::Url::parse(uri).ok()?.query().map(str::to_string)
    } else {
        uri.split_once('?').map(|(_, query)| query.to_string())
    }?;

    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let key = key.to_ascii_lowercase();
        if !matches!(
            key.as_str(),
            "transport" | "rtsp_transport" | "rtsptransport"
        ) {
            continue;
        }
        match value.to_ascii_lowercase().as_str() {
            "tcp" | "interleaved" | "rtp/avp/tcp" => return Some(RtspTransportPreference::Tcp),
            "udp" | "rtp/avp" | "rtp/avp/udp" => return Some(RtspTransportPreference::Udp),
            _ => return None,
        }
    }
    None
}

pub(super) fn interleaved_channel(transport: Option<&str>) -> Option<u8> {
    let transport = transport?;
    if !transport.to_ascii_lowercase().contains("rtp/avp/tcp") {
        return None;
    }
    for part in transport.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("interleaved=") {
            let first = value.split('-').next()?;
            return first.parse::<u8>().ok();
        }
    }
    Some(0)
}

pub(super) fn client_ports(transport: &str) -> Option<(u16, u16)> {
    for part in transport.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("client_port=") {
            let (rtp, rtcp) = value.split_once('-')?;
            return Some((rtp.parse().ok()?, rtcp.parse().ok()?));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        client_ports, interleaved_channel, transport_preference_from_uri, RtspTransportPreference,
    };

    #[test]
    fn parses_interleaved_channel() {
        assert_eq!(
            interleaved_channel(Some("RTP/AVP/TCP;unicast;interleaved=2-3")),
            Some(2)
        );
        assert_eq!(interleaved_channel(Some("RTP/AVP;unicast")), None);
    }

    #[test]
    fn parses_udp_client_ports() {
        assert_eq!(
            client_ports("RTP/AVP/UDP;unicast;client_port=12000-12001"),
            Some((12000, 12001))
        );
    }

    #[test]
    fn parses_transport_preference_from_query() {
        assert_eq!(
            transport_preference_from_uri("rtsp://127.0.0.1/live/test?transport=tcp"),
            Some(RtspTransportPreference::Tcp)
        );
        assert_eq!(
            transport_preference_from_uri("rtsp://127.0.0.1/live/test?rtsp_transport=udp"),
            Some(RtspTransportPreference::Udp)
        );
        assert_eq!(
            transport_preference_from_uri("/live/test?transport=interleaved"),
            Some(RtspTransportPreference::Tcp)
        );
    }
}
