use anyhow::bail;

pub(crate) fn parse_aac_audio_specific_config(config: &[u8]) -> Option<(u32, u16)> {
    if config.len() < 2 {
        return None;
    }

    let audio_object_type = (config[0] >> 3) & 0x1f;
    if audio_object_type == 0 {
        return None;
    }

    let sample_rate_index = ((config[0] & 0x07) << 1) | (config[1] >> 7);
    let sample_rate = if sample_rate_index == 0x0f {
        if config.len() < 5 {
            return None;
        }
        ((u32::from(config[1] & 0x7f)) << 17)
            | (u32::from(config[2]) << 9)
            | (u32::from(config[3]) << 1)
            | u32::from(config[4] >> 7)
    } else {
        aac_sample_rate(sample_rate_index)?
    };

    let channel_config = (config[1] >> 3) & 0x0f;
    Some((sample_rate, u16::from(channel_config.max(1))))
}

pub(crate) fn parse_avcc(decoder_config: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
    if decoder_config.len() < 7 || decoder_config[0] != 1 {
        return None;
    }

    let nal_length_size = usize::from((decoder_config[4] & 0x03) + 1);
    let mut offset = 5usize;
    let mut parameter_sets = Vec::new();

    let sps_count = usize::from(decoder_config.get(offset)? & 0x1f);
    offset += 1;
    for _ in 0..sps_count {
        let size = read_be_u16(decoder_config.get(offset..offset + 2)?)? as usize;
        offset += 2;
        parameter_sets.push(decoder_config.get(offset..offset + size)?.to_vec());
        offset += size;
    }

    let pps_count = usize::from(*decoder_config.get(offset)?);
    offset += 1;
    for _ in 0..pps_count {
        let size = read_be_u16(decoder_config.get(offset..offset + 2)?)? as usize;
        offset += 2;
        parameter_sets.push(decoder_config.get(offset..offset + size)?.to_vec());
        offset += size;
    }

    Some((nal_length_size, parameter_sets))
}

pub(crate) fn build_avcc(parameter_sets: &[Vec<u8>]) -> Option<Vec<u8>> {
    let sps = parameter_sets.iter().find(|nal| nal_type(nal) == Some(7))?;
    let pps: Vec<&Vec<u8>> = parameter_sets
        .iter()
        .filter(|nal| nal_type(nal) == Some(8))
        .collect();
    if pps.is_empty() {
        return None;
    }

    let mut out = vec![
        1,
        *sps.get(1).unwrap_or(&0),
        *sps.get(2).unwrap_or(&0),
        *sps.get(3).unwrap_or(&0),
        0xFF,
        0xE1,
    ];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(pps.len() as u8);
    for nal in pps {
        out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        out.extend_from_slice(nal);
    }
    Some(out)
}

pub(crate) fn avcc_sample_entry(decoder_config: &[u8]) -> Option<(usize, Vec<Vec<u8>>, String)> {
    let (nal_length_size, parameter_sets) = parse_avcc(decoder_config)?;
    let profile_level_id = profile_level_id_from_avcc(decoder_config)?;
    Some((nal_length_size, parameter_sets, profile_level_id))
}

pub(crate) fn parse_hvcc(decoder_config: &[u8]) -> Option<(usize, Vec<Vec<u8>>)> {
    if decoder_config.len() < 23 || decoder_config[0] != 1 {
        return None;
    }

    let nal_length_size = usize::from((decoder_config[21] & 0x03) + 1);
    let array_count = usize::from(decoder_config[22]);
    let mut offset = 23usize;
    let mut parameter_sets = Vec::new();

    for _ in 0..array_count {
        let _array_header = *decoder_config.get(offset)?;
        offset += 1;
        let nal_count = read_be_u16(decoder_config.get(offset..offset + 2)?)? as usize;
        offset += 2;
        for _ in 0..nal_count {
            let size = read_be_u16(decoder_config.get(offset..offset + 2)?)? as usize;
            offset += 2;
            parameter_sets.push(decoder_config.get(offset..offset + size)?.to_vec());
            offset += size;
        }
    }

    Some((nal_length_size, parameter_sets))
}

pub(crate) fn split_avcc_nals(
    mut data: &[u8],
    nal_length_size: usize,
) -> anyhow::Result<Vec<&[u8]>> {
    if !(1..=4).contains(&nal_length_size) {
        bail!("invalid AVCC NAL length size");
    }

    let mut nals = Vec::new();
    while !data.is_empty() {
        if data.len() < nal_length_size {
            bail!("truncated AVCC NAL length");
        }

        let mut length = 0usize;
        for &byte in &data[..nal_length_size] {
            length = (length << 8) | usize::from(byte);
        }
        data = &data[nal_length_size..];

        if data.len() < length {
            bail!("truncated AVCC NAL payload");
        }
        nals.push(&data[..length]);
        data = &data[length..];
    }

    Ok(nals)
}

pub(crate) fn parse_hex(input: &str) -> Option<Vec<u8>> {
    if !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    let bytes = input.as_bytes();
    for index in (0..bytes.len()).step_by(2) {
        let chunk = std::str::from_utf8(&bytes[index..index + 2]).ok()?;
        out.push(u8::from_str_radix(chunk, 16).ok()?);
    }
    Some(out)
}

pub(crate) fn signed_i24(value: i32) -> [u8; 3] {
    [
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    ]
}

pub(crate) fn read_signed_i24(bytes: &[u8]) -> Option<i32> {
    let bytes = bytes.get(0..3)?;
    let value = ((i32::from(bytes[0])) << 16) | ((i32::from(bytes[1])) << 8) | i32::from(bytes[2]);
    Some(if value & 0x0080_0000 != 0 {
        value | !0x00FF_FFFF
    } else {
        value
    })
}

pub(crate) fn nal_type(nal: &[u8]) -> Option<u8> {
    nal.first().map(|byte| byte & 0x1f)
}

fn profile_level_id_from_avcc(decoder_config: &[u8]) -> Option<String> {
    if decoder_config.len() < 4 {
        return None;
    }
    Some(format!(
        "{:02x}{:02x}{:02x}",
        decoder_config[1], decoder_config[2], decoder_config[3]
    ))
}

fn read_be_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes([*bytes.first()?, *bytes.get(1)?]))
}

fn aac_sample_rate(index: u8) -> Option<u32> {
    Some(match index {
        0 => 96_000,
        1 => 88_200,
        2 => 64_000,
        3 => 48_000,
        4 => 44_100,
        5 => 32_000,
        6 => 24_000,
        7 => 22_050,
        8 => 16_000,
        9 => 12_000,
        10 => 11_025,
        11 => 8_000,
        12 => 7_350,
        _ => return None,
    })
}
