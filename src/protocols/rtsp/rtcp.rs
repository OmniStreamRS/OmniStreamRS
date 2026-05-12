use std::time::{SystemTime, UNIX_EPOCH};

pub const RTCP_REPORT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

const VERSION: u8 = 2;
const PT_SR: u8 = 200;
const PT_RR: u8 = 201;
const PT_SDES: u8 = 202;
const PT_BYE: u8 = 203;
const PT_PSFB: u8 = 206;
const FMT_PLI: u8 = 1;
const SDES_CNAME: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcpPacketKind {
    SenderReport,
    ReceiverReport,
    SourceDescription,
    Bye,
    PictureLossIndication,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcpReportBlock {
    pub ssrc: u32,
    pub fraction_lost: u8,
    pub cumulative_lost: i32,
    pub extended_highest_sequence_number: u32,
    pub jitter: u32,
    pub lsr: u32,
    pub dlsr: u32,
}

pub fn compound_sender_report_sdes(
    ssrc: u32,
    rtp_timestamp: u32,
    packets_sent: u32,
    octets_sent: u32,
    cname: &str,
) -> Vec<u8> {
    let (ntp_msw, ntp_lsw) = ntp_timestamp();
    let mut out = Vec::new();

    out.push((VERSION << 6) & 0xc0);
    out.push(PT_SR);
    out.extend_from_slice(&6u16.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.extend_from_slice(&ntp_msw.to_be_bytes());
    out.extend_from_slice(&ntp_lsw.to_be_bytes());
    out.extend_from_slice(&rtp_timestamp.to_be_bytes());
    out.extend_from_slice(&packets_sent.to_be_bytes());
    out.extend_from_slice(&octets_sent.to_be_bytes());

    append_sdes(&mut out, ssrc, cname);
    out
}

pub fn compact_ntp_now() -> u32 {
    let (msw, lsw) = ntp_timestamp();
    compact_ntp(msw, lsw)
}

pub fn rtt_ms(now_compact_ntp: u32, lsr: u32, dlsr: u32) -> Option<u32> {
    if lsr == 0 || dlsr == 0 {
        return None;
    }
    let delay = now_compact_ntp.wrapping_sub(lsr).wrapping_sub(dlsr);
    Some(((u64::from(delay) * 1000) >> 16).min(u64::from(u32::MAX)) as u32)
}

pub fn packet_kinds(mut data: &[u8]) -> Vec<RtcpPacketKind> {
    let mut kinds = Vec::new();
    while data.len() >= 4 {
        if data[0] >> 6 != VERSION {
            break;
        }
        let count_or_fmt = data[0] & 0x1f;
        let packet_type = data[1];
        let words = u16::from_be_bytes([data[2], data[3]]) as usize + 1;
        let packet_len = words.saturating_mul(4);
        if packet_len < 4 || packet_len > data.len() {
            break;
        }
        let kind = match (packet_type, count_or_fmt) {
            (PT_SR, _) => RtcpPacketKind::SenderReport,
            (PT_RR, _) => RtcpPacketKind::ReceiverReport,
            (PT_SDES, _) => RtcpPacketKind::SourceDescription,
            (PT_BYE, _) => RtcpPacketKind::Bye,
            (PT_PSFB, FMT_PLI) => RtcpPacketKind::PictureLossIndication,
            (other, _) => RtcpPacketKind::Unknown(other),
        };
        kinds.push(kind);
        data = &data[packet_len..];
    }
    kinds
}

pub fn report_blocks(mut data: &[u8]) -> Vec<RtcpReportBlock> {
    let mut reports = Vec::new();
    while data.len() >= 4 {
        if data[0] >> 6 != VERSION {
            break;
        }
        let report_count = usize::from(data[0] & 0x1f);
        let packet_type = data[1];
        let words = u16::from_be_bytes([data[2], data[3]]) as usize + 1;
        let packet_len = words.saturating_mul(4);
        if packet_len < 4 || packet_len > data.len() {
            break;
        }
        let packet = &data[..packet_len];
        let report_offset = match packet_type {
            PT_RR => 8,
            PT_SR => 28,
            _ => {
                data = &data[packet_len..];
                continue;
            }
        };
        for index in 0..report_count {
            let offset = report_offset + index * 24;
            let Some(block) = packet.get(offset..offset + 24) else {
                break;
            };
            reports.push(parse_report_block(block));
        }
        data = &data[packet_len..];
    }
    reports
}

fn append_sdes(out: &mut Vec<u8>, ssrc: u32, cname: &str) {
    let cname = cname.as_bytes();
    let cname = &cname[..cname.len().min(u8::MAX as usize)];
    let body_len = 4 + 2 + cname.len() + 1;
    let padded_body_len = body_len.next_multiple_of(4);
    let length_words_minus_one = (padded_body_len / 4) as u16;

    out.push((VERSION << 6) | 1);
    out.push(PT_SDES);
    out.extend_from_slice(&length_words_minus_one.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.push(SDES_CNAME);
    out.push(cname.len() as u8);
    out.extend_from_slice(cname);
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn ntp_timestamp() -> (u32, u32) {
    const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs().saturating_add(NTP_UNIX_OFFSET) as u32;
    let fraction = ((u64::from(now.subsec_nanos()) << 32) / 1_000_000_000) as u32;
    (seconds, fraction)
}

fn compact_ntp(msw: u32, lsw: u32) -> u32 {
    ((msw & 0xffff) << 16) | (lsw >> 16)
}

fn parse_report_block(block: &[u8]) -> RtcpReportBlock {
    let cumulative_lost =
        ((i32::from(block[5])) << 16) | ((i32::from(block[6])) << 8) | i32::from(block[7]);
    let cumulative_lost = if cumulative_lost & 0x0080_0000 != 0 {
        cumulative_lost | !0x00ff_ffff
    } else {
        cumulative_lost
    };
    RtcpReportBlock {
        ssrc: u32::from_be_bytes([block[0], block[1], block[2], block[3]]),
        fraction_lost: block[4],
        cumulative_lost,
        extended_highest_sequence_number: u32::from_be_bytes([
            block[8], block[9], block[10], block[11],
        ]),
        jitter: u32::from_be_bytes([block[12], block[13], block[14], block[15]]),
        lsr: u32::from_be_bytes([block[16], block[17], block[18], block[19]]),
        dlsr: u32::from_be_bytes([block[20], block[21], block[22], block[23]]),
    }
}

#[cfg(test)]
mod tests {
    use super::{compound_sender_report_sdes, packet_kinds, report_blocks, RtcpPacketKind};

    #[test]
    fn builds_compound_sr_sdes() {
        let packet = compound_sender_report_sdes(0x1122_3344, 90_000, 10, 1200, "test");
        assert_eq!(packet[0] >> 6, 2);
        assert_eq!(packet[1], 200);
        assert_eq!(&packet[4..8], &0x1122_3344u32.to_be_bytes());
        assert_eq!(
            packet_kinds(&packet),
            vec![
                RtcpPacketKind::SenderReport,
                RtcpPacketKind::SourceDescription,
            ]
        );
    }

    #[test]
    fn parses_receiver_report_and_pli() {
        let rr = [0x80, 201, 0, 1, 0, 0, 0, 1];
        let pli = [0x81, 206, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2];
        assert_eq!(packet_kinds(&rr), vec![RtcpPacketKind::ReceiverReport]);
        assert_eq!(
            packet_kinds(&pli),
            vec![RtcpPacketKind::PictureLossIndication]
        );
    }

    #[test]
    fn parses_receiver_report_block() {
        let rr = [
            0x81, 201, 0, 7, 0, 0, 0, 1, 0x11, 0x22, 0x33, 0x44, 5, 0, 0, 2, 0, 0, 0, 9, 0, 0, 0,
            7, 0, 0, 0, 8, 0, 0, 0, 9,
        ];
        let blocks = report_blocks(&rr);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].ssrc, 0x1122_3344);
        assert_eq!(blocks[0].fraction_lost, 5);
        assert_eq!(blocks[0].cumulative_lost, 2);
        assert_eq!(blocks[0].jitter, 7);
        assert_eq!(blocks[0].lsr, 8);
        assert_eq!(blocks[0].dlsr, 9);
    }

    #[test]
    fn computes_rtt_from_compact_ntp() {
        let now = 0x0003_0000;
        let lsr = 0x0001_0000;
        let dlsr = 0x0000_8000;
        assert_eq!(super::rtt_ms(now, lsr, dlsr), Some(1500));
        assert_eq!(super::rtt_ms(now, 0, dlsr), None);
    }
}
